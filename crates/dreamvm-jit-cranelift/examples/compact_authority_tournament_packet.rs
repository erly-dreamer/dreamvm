//! Print deterministic retained-state evidence for compact code authority.

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use dreamvm_ir::{BeamSourceIdentity, RawBeamSha256};
use dreamvm_jit_cranelift::{
    BindingQuiescence, BindingTableId, BuildRequest, CanonicalDefinitionClosure,
    Compact16CodeBindingTable, CompactAuthorityAccountedRetainedStateBounds,
    CompactAuthorityAccountedRetainedStateCandidate, CompactAuthorityAccountedRetainedStatePhase,
    CompactAuthorityAccountedRetainedStatePhaseEvidence,
    CompactAuthorityAccountedRetainedStatePopulation,
    CompactAuthorityAccountedRetainedStateTournamentPacket,
    CompactAuthorityAccountedRetainedStateTrace, CompactCodeBindingTable, CompactTableLimits,
    CompactTokenPolicy, Heap8CodeBindingTable, ModuleGeneration, ModuleId, NativeTextMemory,
    ShareableTextIdentity, TextArtifactRef, TextArtifactStore, TextBacking, TextStoreId,
    TextStoreLimits, VmDomainId, Wide24CodeBindingTable,
    capture_compact_authority_accounted_retained_state_tournament,
};
use dreamvm_native_code::{
    ArtifactDimensions, ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity, Fingerprint,
    NATIVE_ABI_VERSION, NativeEmissionRecipe, NativeFunctionIdentity, NativeFunctionRole,
    PersistentArtifactKey, RuntimeIdentity, TargetSpec,
};

fn nonzero(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("example identity is nonzero")
}

fn identity() -> ShareableTextIdentity {
    let artifact = PersistentArtifactKey::try_new(
        BeamSourceIdentity::RawBeam(RawBeamSha256::new([0xc1; 32])),
        ArtifactDimensions {
            schemas: ArtifactSchemaVersions {
                native_abi: NATIVE_ABI_VERSION,
                manifest: 1,
                lowering: 1,
                helper: 1,
                dispatch: 1,
                admission: 1,
                deopt: 1,
                continuation: 1,
                cost: 1,
            },
            compiler: CompilerIdentity {
                backend: "compact-authority-example".to_owned(),
                version: "v1".to_owned(),
                shared_flags: BTreeMap::new(),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29".to_owned(),
                runtime_profile: "compact-authority-example".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: Fingerprint::new([0xc2; 32]),
                bif_abi: Fingerprint::new([0xc3; 32]),
            },
        },
    )
    .expect("raw example source admits a persistent identity");
    let closure = CanonicalDefinitionClosure::try_new(
        NativeFunctionIdentity::new(2, NativeFunctionRole::Entry),
        NativeEmissionRecipe::Ordinary { entry_label: 2 },
        Vec::new(),
    )
    .expect("example definition is closed");
    ShareableTextIdentity::try_new(artifact, vec![closure]).expect("example identity is shareable")
}

fn store() -> TextArtifactStore {
    TextArtifactStore::new(
        TextStoreId::new(nonzero(501)),
        TextStoreLimits {
            max_entries: 1,
            max_bytes: 4_096,
            max_metadata_bytes: 8 * 1024 * 1024,
            max_outcomes: 8,
        },
        1,
    )
    .expect("example store has valid fixed capacities")
}

fn published_text(store: &TextArtifactStore) -> TextArtifactRef {
    let permit = match store.request_build(identity(), 256) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("first request must own the example build"),
    };
    permit
        .publish(NativeTextMemory {
            backing: TextBacking::JitArenaShadow,
            text_bytes: 128,
            descriptor_bytes: 8,
            source_map_bytes: 8,
            relocation_bytes: 8,
        })
        .expect("example text publishes")
}

fn table_id(vm: u64, instance: u64) -> BindingTableId {
    BindingTableId::new(VmDomainId::new(nonzero(vm)), nonzero(instance))
}

fn limits() -> CompactTableLimits {
    CompactTableLimits {
        max_segments: 2,
        slots_per_segment: 4,
        max_free_slots: 8,
        max_routes: 4,
    }
}

fn module(value: u64) -> ModuleId {
    ModuleId::new(nonzero(value))
}

fn generation(value: u64) -> ModuleGeneration {
    ModuleGeneration::new(nonzero(value))
}

fn publish<P: CompactTokenPolicy>(
    table: &CompactCodeBindingTable<P>,
    text: TextArtifactRef,
    module: ModuleId,
    generation_value: u64,
) -> dreamvm_jit_cranelift::CompactBindingRef<P> {
    let token = table
        .prepare_publication(module, generation(generation_value))
        .expect("publication prepares");
    table
        .publish_current(token, text)
        .expect("publication commits")
}

macro_rules! candidate_trace {
    ($table_ty:ty, $candidate:expr, $id:expr, $text:expr) => {{
        let table = <$table_ty>::new($id, limits()).expect("candidate table");
        let empty = CompactAuthorityAccountedRetainedStatePhaseEvidence::capture(
            CompactAuthorityAccountedRetainedStatePhase::Empty,
            &table,
        )
        .expect("empty evidence");

        let old = publish(&table, $text.clone(), module(1), 1);
        let second = publish(&table, $text.clone(), module(2), 1);
        let published = CompactAuthorityAccountedRetainedStatePhaseEvidence::capture(
            CompactAuthorityAccountedRetainedStatePhase::Published,
            &table,
        )
        .expect("published evidence");

        let active = table.enter(&old).expect("active authority");
        let suspended = table
            .enter(&old)
            .expect("suspended source")
            .suspend()
            .expect("suspended authority");
        let exit = table
            .enter(&old)
            .expect("exit source")
            .into_exit()
            .expect("exit authority");
        let statepoint_source = table.enter(&old).expect("statepoint source");
        let statepoint = statepoint_source
            .acquire_statepoint()
            .expect("statepoint authority");
        drop(statepoint_source);
        let exact_source = table.enter(&old).expect("exact-generation source");
        let exact = exact_source
            .acquire_exact_generation_reference()
            .expect("exact-generation authority");
        drop(exact_source);

        let current = publish(&table, $text.clone(), module(1), 2);
        let reloaded = CompactAuthorityAccountedRetainedStatePhaseEvidence::capture(
            CompactAuthorityAccountedRetainedStatePhase::Reloaded,
            &table,
        )
        .expect("reloaded evidence");

        table.hard_purge(&old).expect("old purge commits");
        let purging = CompactAuthorityAccountedRetainedStatePhaseEvidence::capture(
            CompactAuthorityAccountedRetainedStatePhase::Purging,
            &table,
        )
        .expect("purging evidence");

        table.begin_close();
        let closing = CompactAuthorityAccountedRetainedStatePhaseEvidence::capture(
            CompactAuthorityAccountedRetainedStatePhase::Closing,
            &table,
        )
        .expect("closing evidence");

        drop(active);
        suspended.materialize();
        exit.consume();
        statepoint.release();
        exact.release();
        let closed = CompactAuthorityAccountedRetainedStatePhaseEvidence::capture(
            CompactAuthorityAccountedRetainedStatePhase::Closed,
            &table,
        )
        .expect("closed evidence");
        let _ = (second, current);

        CompactAuthorityAccountedRetainedStateTrace {
            candidate: $candidate,
            phases: [empty, published, reloaded, purging, closing, closed],
        }
    }};
}

fn traces(vm: u64, text: &TextArtifactRef) -> [CompactAuthorityAccountedRetainedStateTrace; 3] {
    [
        candidate_trace!(
            Compact16CodeBindingTable,
            CompactAuthorityAccountedRetainedStateCandidate::Compact16,
            table_id(vm, 1),
            text
        ),
        candidate_trace!(
            Wide24CodeBindingTable,
            CompactAuthorityAccountedRetainedStateCandidate::Wide24,
            table_id(vm, 2),
            text
        ),
        candidate_trace!(
            Heap8CodeBindingTable,
            CompactAuthorityAccountedRetainedStateCandidate::Heap8,
            table_id(vm, 3),
            text
        ),
    ]
}

const fn phase_index(phase: CompactAuthorityAccountedRetainedStatePhase) -> usize {
    match phase {
        CompactAuthorityAccountedRetainedStatePhase::Empty => 0,
        CompactAuthorityAccountedRetainedStatePhase::Published => 1,
        CompactAuthorityAccountedRetainedStatePhase::Reloaded => 2,
        CompactAuthorityAccountedRetainedStatePhase::Purging => 3,
        CompactAuthorityAccountedRetainedStatePhase::Closing => 4,
        CompactAuthorityAccountedRetainedStatePhase::Closed => 5,
    }
}

fn population(
    traces: &[CompactAuthorityAccountedRetainedStateTrace; 3],
    phase: CompactAuthorityAccountedRetainedStatePhase,
    vms: u64,
    holders_per_vm: BindingQuiescence,
) -> CompactAuthorityAccountedRetainedStatePopulation {
    let state = &traces[0].phases[phase_index(phase)].state;
    CompactAuthorityAccountedRetainedStatePopulation {
        phase,
        vms,
        routes_per_vm: state.route_count,
        bindings_per_vm: state.logically_resident_bindings,
        holders_per_vm,
    }
}

fn populations(
    traces: &[CompactAuthorityAccountedRetainedStateTrace; 3],
) -> [CompactAuthorityAccountedRetainedStatePopulation; 4] {
    let live = BindingQuiescence {
        active: 1,
        suspended: 1,
        exit_records: 1,
        statepoints: 1,
        exact_generation_references: 1,
    };
    [
        population(
            traces,
            CompactAuthorityAccountedRetainedStatePhase::Empty,
            1,
            BindingQuiescence::default(),
        ),
        population(
            traces,
            CompactAuthorityAccountedRetainedStatePhase::Reloaded,
            1,
            live,
        ),
        population(
            traces,
            CompactAuthorityAccountedRetainedStatePhase::Reloaded,
            2,
            live,
        ),
        population(
            traces,
            CompactAuthorityAccountedRetainedStatePhase::Reloaded,
            1,
            BindingQuiescence {
                suspended: 1_000_000,
                ..BindingQuiescence::default()
            },
        ),
    ]
}

fn packet(
    traces: &[CompactAuthorityAccountedRetainedStateTrace; 3],
) -> CompactAuthorityAccountedRetainedStateTournamentPacket {
    let populations = populations(traces);
    capture_compact_authority_accounted_retained_state_tournament(
        CompactAuthorityAccountedRetainedStateBounds {
            max_population_rows: populations.len(),
            max_vm_population: 2,
            max_live_holders_per_vm: 1_000_000,
        },
        &populations,
        traces,
    )
    .expect("explicit populations produce a conserving packet")
}

fn print_packet(packet: &CompactAuthorityAccountedRetainedStateTournamentPacket) {
    println!(
        "packet schema={} selected={} quiet_host_required={} conserves={} populations={} candidates={} rows={}",
        packet.schema,
        packet.selected_for_production,
        packet.quiet_host_required,
        packet.conserves(),
        packet.accounted_retained_state_populations.len(),
        packet.candidate_packets.len(),
        packet.accounted_retained_state_rows.len(),
    );
    for candidate in &packet.candidate_packets {
        for evidence in &candidate.phases {
            let state = &evidence.state;
            let memory = &evidence.accounted_retained_state;
            println!(
                "phase candidate={} table_vm={} table_instance={} phase={:?} routes={} bindings={} holders={} segment_capacity_bytes={} slot_capacity_bytes={} free_slot_capacity_bytes={} route_capacity_bytes={} holder_bytes={} accounted_bytes={} conserves={}",
                candidate.candidate.name(),
                candidate.table.vm.get(),
                candidate.table.instance.get(),
                evidence.phase,
                state.route_count,
                state.logically_resident_bindings,
                state.live_holders,
                memory.shared.segment_owner_capacity_bytes,
                memory.shared.slot_capacity_bytes,
                memory.shared.free_slot_capacity_bytes,
                memory.shared.route_capacity_bytes,
                memory.retained_authority.current_accounted_bytes,
                memory.current_accounted_bytes,
                evidence.conserves(),
            );
        }
    }
    for row in &packet.accounted_retained_state_rows {
        let counts = row.population_counts;
        let shared = row.accounted_retained_state_shared_bytes;
        let holders = row.accounted_retained_state_holder_bytes;
        println!(
            "row population={} candidate={} phase={:?} vms={} routes={} bindings={} active={} suspended={} exit_records={} statepoints={} exact_generation_references={} live_holders={} table_payload_bytes={} segment_capacity_bytes={} slot_capacity_bytes={} free_slot_capacity_bytes={} route_capacity_bytes={} shared_bytes={} holder_outer_bytes={} holder_heap_cell_bytes={} holder_arc_subset_bytes={} holder_bytes={} accounted_bytes={} unavailable={:?}",
            row.population_ordinal,
            row.candidate.name(),
            row.phase,
            counts.vms,
            counts.routes,
            counts.bindings,
            counts.active,
            counts.suspended,
            counts.exit_records,
            counts.statepoints,
            counts.exact_generation_references,
            counts.live_holders,
            shared.table_payload_bytes,
            shared.segment_owner_capacity_bytes,
            shared.slot_capacity_bytes,
            shared.free_slot_capacity_bytes,
            shared.route_capacity_bytes,
            shared.current_accounted_bytes,
            holders.current_outer_bytes,
            holders.current_unique_heap_cell_payload_bytes,
            holders.current_retained_table_arc_handle_bytes,
            holders.current_accounted_bytes,
            row.accounted_retained_state_bytes,
            row.accounted_retained_state_unavailable,
        );
    }
    for category in packet.accounted_retained_state_excluded {
        println!("excluded category={category:?}");
    }
}

fn main() {
    let store = store();
    let text = published_text(&store);
    let first_traces = traces(501, &text);
    let second_traces = traces(502, &text);
    let first = packet(&first_traces);
    let repeated = packet(&first_traces);
    let second = packet(&second_traces);

    print_packet(&first);
    println!(
        "isolation deterministic={} same_populations={} same_rows={}",
        first == repeated,
        first.accounted_retained_state_populations == second.accounted_retained_state_populations,
        first.accounted_retained_state_rows == second.accounted_retained_state_rows,
    );
    for (first_candidate, second_candidate) in first
        .candidate_packets
        .iter()
        .zip(&second.candidate_packets)
    {
        println!(
            "isolation candidate={} first_table_vm={} second_table_vm={} distinct_table={}",
            first_candidate.candidate.name(),
            first_candidate.table.vm.get(),
            second_candidate.table.vm.get(),
            first_candidate.table != second_candidate.table,
        );
    }
}
