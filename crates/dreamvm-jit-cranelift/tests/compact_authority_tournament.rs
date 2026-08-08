//! Aggregate retained-state tournament for compact code authority.

#![cfg(all(
    feature = "code-lifetime-tournament",
    not(feature = "code-lifetime-tournament-loom")
))]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU64;

use dreamvm_ir::{BeamSourceIdentity, RawBeamSha256};
use dreamvm_jit_cranelift::{
    BindingQuiescence, BindingTableId, BuildRequest, CanonicalDefinitionClosure,
    Compact16CodeBindingTable, CompactAuthorityAccountedRetainedStateBounds,
    CompactAuthorityAccountedRetainedStateCandidate, CompactAuthorityAccountedRetainedStateError,
    CompactAuthorityAccountedRetainedStateExcluded, CompactAuthorityAccountedRetainedStatePhase,
    CompactAuthorityAccountedRetainedStatePhaseEvidence,
    CompactAuthorityAccountedRetainedStatePopulation, CompactAuthorityAccountedRetainedStateRow,
    CompactAuthorityAccountedRetainedStateTournamentPacket,
    CompactAuthorityAccountedRetainedStateTrace, CompactCodeBindingTable, CompactTableLimits,
    CompactTokenPolicy, Heap8CodeBindingTable,
    MAX_COMPACT_AUTHORITY_ACCOUNTED_RETAINED_STATE_POPULATIONS, ModuleGeneration, ModuleId,
    NativeTextMemory, ShareableTextIdentity, TextArtifactRef, TextArtifactStore, TextBacking,
    TextStoreId, TextStoreLimits, VmDomainId, Wide24CodeBindingTable,
    capture_compact_authority_accounted_retained_state_tournament,
};
use dreamvm_native_code::{
    ArtifactDimensions, ArtifactSchemaVersions, CodegenPolicy, CompilerIdentity, Fingerprint,
    NATIVE_ABI_VERSION, NativeEmissionRecipe, NativeFunctionIdentity, NativeFunctionRole,
    PersistentArtifactKey, RuntimeIdentity, TargetSpec,
};

fn nonzero(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("test identity is nonzero")
}

fn identity(seed: u8) -> ShareableTextIdentity {
    let artifact = PersistentArtifactKey::try_new(
        BeamSourceIdentity::RawBeam(RawBeamSha256::new([seed; 32])),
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
                backend: "compact-authority-tournament".to_owned(),
                version: "v1".to_owned(),
                shared_flags: BTreeMap::new(),
            },
            target: TargetSpec::baseline_x86_64_linux(),
            codegen: CodegenPolicy::initial_static_object(),
            runtime: RuntimeIdentity {
                otp_release: "29".to_owned(),
                runtime_profile: "compact-authority-tournament".to_owned(),
                runtime_archives: BTreeMap::new(),
                features: BTreeSet::new(),
                capabilities: BTreeSet::new(),
                helper_abi: Fingerprint::new([0xd1; 32]),
                bif_abi: Fingerprint::new([0xd2; 32]),
            },
        },
    )
    .expect("raw source identity");
    let definition = NativeFunctionIdentity::new(2, NativeFunctionRole::Entry);
    let closure = CanonicalDefinitionClosure::try_new(
        definition,
        NativeEmissionRecipe::Ordinary { entry_label: 2 },
        Vec::new(),
    )
    .expect("canonical definition");
    ShareableTextIdentity::try_new(artifact, vec![closure]).expect("closed identity")
}

fn store(id: u64) -> TextArtifactStore {
    TextArtifactStore::new(
        TextStoreId::new(nonzero(id)),
        TextStoreLimits {
            max_entries: 1,
            max_bytes: 4_096,
            max_metadata_bytes: 8 * 1024 * 1024,
            max_outcomes: 8,
        },
        1,
    )
    .expect("test store has valid capacities")
}

fn published_text(store: &TextArtifactStore, seed: u8) -> TextArtifactRef {
    let permit = match store.request_build(identity(seed), 256) {
        BuildRequest::Admitted(permit) => permit,
        _ => panic!("test build admitted"),
    };
    permit
        .publish(NativeTextMemory {
            backing: TextBacking::JitArenaShadow,
            text_bytes: 128,
            descriptor_bytes: 8,
            source_map_bytes: 8,
            relocation_bytes: 8,
        })
        .expect("test text publishes")
}

fn table_id(vm: u64, allocation: u64) -> BindingTableId {
    BindingTableId::new(VmDomainId::new(nonzero(vm)), nonzero(allocation))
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
        let exact_source = table.enter(&old).expect("exact source");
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

fn traces(
    vm: u64,
    allocation: u64,
    text: &TextArtifactRef,
) -> [CompactAuthorityAccountedRetainedStateTrace; 3] {
    [
        candidate_trace!(
            Compact16CodeBindingTable,
            CompactAuthorityAccountedRetainedStateCandidate::Compact16,
            table_id(vm, allocation),
            text
        ),
        candidate_trace!(
            Wide24CodeBindingTable,
            CompactAuthorityAccountedRetainedStateCandidate::Wide24,
            table_id(vm, allocation + 1),
            text
        ),
        candidate_trace!(
            Heap8CodeBindingTable,
            CompactAuthorityAccountedRetainedStateCandidate::Heap8,
            table_id(vm, allocation + 2),
            text
        ),
    ]
}

fn phase_population(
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

fn populations(
    traces: &[CompactAuthorityAccountedRetainedStateTrace; 3],
) -> Vec<CompactAuthorityAccountedRetainedStatePopulation> {
    let live = BindingQuiescence {
        active: 1,
        suspended: 1,
        exit_records: 1,
        statepoints: 1,
        exact_generation_references: 1,
    };
    vec![
        phase_population(
            traces,
            CompactAuthorityAccountedRetainedStatePhase::Empty,
            0,
            BindingQuiescence::default(),
        ),
        phase_population(
            traces,
            CompactAuthorityAccountedRetainedStatePhase::Published,
            2,
            BindingQuiescence::default(),
        ),
        phase_population(
            traces,
            CompactAuthorityAccountedRetainedStatePhase::Reloaded,
            2,
            live,
        ),
        phase_population(
            traces,
            CompactAuthorityAccountedRetainedStatePhase::Purging,
            2,
            live,
        ),
        phase_population(
            traces,
            CompactAuthorityAccountedRetainedStatePhase::Closing,
            2,
            live,
        ),
        phase_population(
            traces,
            CompactAuthorityAccountedRetainedStatePhase::Closed,
            2,
            BindingQuiescence::default(),
        ),
        phase_population(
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

fn bounds(rows: usize) -> CompactAuthorityAccountedRetainedStateBounds {
    CompactAuthorityAccountedRetainedStateBounds {
        max_population_rows: rows,
        max_vm_population: 20,
        max_live_holders_per_vm: 1_000_000,
    }
}

fn row(
    packet: &CompactAuthorityAccountedRetainedStateTournamentPacket,
    population_ordinal: u64,
    candidate: CompactAuthorityAccountedRetainedStateCandidate,
) -> &CompactAuthorityAccountedRetainedStateRow {
    packet
        .accounted_retained_state_rows
        .iter()
        .find(|row| row.population_ordinal == population_ordinal && row.candidate == candidate)
        .expect("candidate density row")
}

#[test]
fn packet_compares_every_phase_population_and_layout_without_selecting() {
    let store = store(401);
    let text = published_text(&store, 1);
    let traces = traces(401, 1, &text);
    let populations = populations(&traces);
    let packet = capture_compact_authority_accounted_retained_state_tournament(
        bounds(populations.len()),
        &populations,
        &traces,
    )
    .expect("aggregate packet");

    assert!(packet.conserves());
    assert!(!packet.selected_for_production);
    assert!(!packet.quiet_host_required);
    assert_eq!(
        packet
            .candidate_packets
            .iter()
            .map(|candidate| candidate.candidate)
            .collect::<Vec<_>>(),
        CompactAuthorityAccountedRetainedStateCandidate::ALL
    );
    for candidate in &packet.candidate_packets {
        assert!(candidate.phases.iter().all(|phase| phase.conserves()));
        assert_eq!(candidate.phases[1].state.state_ledger.publications, 2);
        assert_eq!(candidate.phases[2].state.state_ledger.reloads, 1);
        assert_eq!(candidate.phases[3].state.state_ledger.hard_purge_commits, 1);
        assert_eq!(candidate.phases[4].state.state_ledger.close_begins, 1);
        assert_eq!(candidate.phases[5].state.state_ledger.close_completions, 1);
        assert!(
            candidate.phases[2]
                .accounted_retained_state
                .shared
                .slot_capacity_bytes
                >= candidate.phases[2]
                    .accounted_retained_state
                    .shared
                    .slot_initialized_bytes
        );
        assert!(
            candidate.phases[2]
                .accounted_retained_state
                .shared
                .route_capacity_bytes
                >= candidate.phases[2]
                    .accounted_retained_state
                    .shared
                    .route_initialized_bytes
        );
    }
    for candidate in CompactAuthorityAccountedRetainedStateCandidate::ALL {
        let index = candidate_index(candidate);
        let observed = &packet.candidate_packets[index].phases[2].accounted_retained_state;
        let projected = row(&packet, 2, candidate);
        assert_eq!(
            projected.accounted_retained_state_bytes,
            observed.current_accounted_bytes * 2
        );
        assert_eq!(
            projected
                .accounted_retained_state_shared_bytes
                .slot_capacity_bytes,
            observed.shared.slot_capacity_bytes * 2
        );
        assert_eq!(
            projected
                .accounted_retained_state_shared_bytes
                .route_capacity_bytes,
            observed.shared.route_capacity_bytes * 2
        );
    }

    let compact = row(
        &packet,
        6,
        CompactAuthorityAccountedRetainedStateCandidate::Compact16,
    );
    let wide = row(
        &packet,
        6,
        CompactAuthorityAccountedRetainedStateCandidate::Wide24,
    );
    let heap = row(
        &packet,
        6,
        CompactAuthorityAccountedRetainedStateCandidate::Heap8,
    );
    assert_eq!(compact.population_counts.suspended, 1_000_000);
    assert_eq!(wide.population_counts.suspended, 1_000_000);
    assert_eq!(heap.population_counts.suspended, 1_000_000);
    assert_eq!(
        compact
            .accounted_retained_state_holder_bytes
            .current_unique_heap_cell_payload_bytes,
        0
    );
    assert_eq!(
        wide.accounted_retained_state_holder_bytes
            .current_unique_heap_cell_payload_bytes,
        0
    );
    assert!(
        heap.accounted_retained_state_holder_bytes
            .current_unique_heap_cell_payload_bytes
            > 0
    );
    for candidate in [compact, wide, heap] {
        assert_eq!(
            candidate.accounted_retained_state_bytes,
            candidate
                .accounted_retained_state_shared_bytes
                .current_accounted_bytes
                + candidate
                    .accounted_retained_state_holder_bytes
                    .current_accounted_bytes
        );
        assert_eq!(
            candidate.accounted_retained_state_unavailable,
            packet.candidate_packets[candidate_index(candidate.candidate)].phases[2]
                .accounted_retained_state
                .unavailable
        );
    }
    assert!(
        packet
            .accounted_retained_state_excluded
            .contains(&CompactAuthorityAccountedRetainedStateExcluded::AllocatorTransientPeak)
    );
    assert!(
        packet
            .accounted_retained_state_excluded
            .contains(&CompactAuthorityAccountedRetainedStateExcluded::WholeVmOrSystemMemory)
    );
    assert!(packet.accounted_retained_state_excluded.contains(
        &CompactAuthorityAccountedRetainedStateExcluded::HostGlobalRssTimingAndThroughput
    ));
    assert!(
        packet
            .accounted_retained_state_excluded
            .contains(&CompactAuthorityAccountedRetainedStateExcluded::CallerOwnedTableHandles)
    );
    assert!(packet.accounted_retained_state_excluded.contains(
        &CompactAuthorityAccountedRetainedStateExcluded::PublicationTokensWithoutLiveCensus
    ));
    assert!(packet.accounted_retained_state_excluded.contains(
        &CompactAuthorityAccountedRetainedStateExcluded::BindingReferencesWithoutLiveCensus
    ));
    assert_eq!(packet.accounted_retained_state_excluded.len(), 8);
}

const fn candidate_index(candidate: CompactAuthorityAccountedRetainedStateCandidate) -> usize {
    match candidate {
        CompactAuthorityAccountedRetainedStateCandidate::Compact16 => 0,
        CompactAuthorityAccountedRetainedStateCandidate::Wide24 => 1,
        CompactAuthorityAccountedRetainedStateCandidate::Heap8 => 2,
    }
}

#[test]
fn repeat_capture_is_deterministic_and_vm_identity_does_not_change_density() {
    let store = store(402);
    let text = published_text(&store, 2);
    let first_traces = traces(402, 1, &text);
    let second_traces = traces(403, 1, &text);
    let first_populations = populations(&first_traces);
    let second_populations = populations(&second_traces);

    let first = capture_compact_authority_accounted_retained_state_tournament(
        bounds(first_populations.len()),
        &first_populations,
        &first_traces,
    )
    .expect("first VM packet");
    let repeated = capture_compact_authority_accounted_retained_state_tournament(
        bounds(first_populations.len()),
        &first_populations,
        &first_traces,
    )
    .expect("repeat packet");
    assert_eq!(first, repeated);

    let second = capture_compact_authority_accounted_retained_state_tournament(
        bounds(second_populations.len()),
        &second_populations,
        &second_traces,
    )
    .expect("second VM packet");
    assert_ne!(
        first.candidate_packets[0].table.vm,
        second.candidate_packets[0].table.vm
    );
    assert_eq!(
        first.accounted_retained_state_populations,
        second.accounted_retained_state_populations
    );
    assert_eq!(
        first.accounted_retained_state_rows,
        second.accounted_retained_state_rows
    );
    assert!(first.conserves());
    assert!(second.conserves());
    assert_eq!(store.snapshot().live_binding_leases, 0);
}

#[test]
fn zero_rows_and_zero_vm_population_remain_exact() {
    let store = store(404);
    let text = published_text(&store, 3);
    let traces = traces(404, 1, &text);
    let empty =
        capture_compact_authority_accounted_retained_state_tournament(bounds(0), &[], &traces)
            .expect("empty packet is bounded");
    assert!(empty.accounted_retained_state_populations.is_empty());
    assert!(empty.accounted_retained_state_rows.is_empty());
    assert!(empty.conserves());

    let zero = [phase_population(
        &traces,
        CompactAuthorityAccountedRetainedStatePhase::Empty,
        0,
        BindingQuiescence::default(),
    )];
    let packet =
        capture_compact_authority_accounted_retained_state_tournament(bounds(1), &zero, &traces)
            .expect("zero-VM packet");
    for candidate in CompactAuthorityAccountedRetainedStateCandidate::ALL {
        let row = row(&packet, 0, candidate);
        assert_eq!(row.population_counts.live_holders, 0);
        assert_eq!(
            row.accounted_retained_state_shared_bytes
                .current_accounted_bytes,
            0
        );
        assert_eq!(
            row.accounted_retained_state_holder_bytes
                .current_accounted_bytes,
            0
        );
        assert_eq!(row.accounted_retained_state_bytes, 0);
    }
}

#[test]
fn allocation_bound_and_arithmetic_overflow_return_no_partial_packet() {
    let store = store(405);
    let text = published_text(&store, 4);
    let traces = traces(405, 1, &text);
    let before = traces.clone();
    let one = [phase_population(
        &traces,
        CompactAuthorityAccountedRetainedStatePhase::Published,
        1,
        BindingQuiescence::default(),
    )];
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(bounds(0), &one, &traces),
        Err(CompactAuthorityAccountedRetainedStateError::AllocationFailed)
    );
    assert_eq!(traces, before);

    let overflow = [CompactAuthorityAccountedRetainedStatePopulation {
        vms: u64::MAX,
        ..one[0]
    }];
    let overflow_bounds = CompactAuthorityAccountedRetainedStateBounds {
        max_population_rows: 1,
        max_vm_population: u64::MAX,
        max_live_holders_per_vm: 0,
    };
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(
            overflow_bounds,
            &overflow,
            &traces
        ),
        Err(CompactAuthorityAccountedRetainedStateError::ArithmeticOverflow)
    );
    assert_eq!(traces, before);
}

#[test]
fn mismatched_phase_capacity_and_phase_order_are_rejected() {
    let store = store(406);
    let text = published_text(&store, 5);
    let traces = traces(406, 1, &text);
    let before = traces.clone();
    let mismatched = [CompactAuthorityAccountedRetainedStatePopulation {
        routes_per_vm: 3,
        ..phase_population(
            &traces,
            CompactAuthorityAccountedRetainedStatePhase::Published,
            1,
            BindingQuiescence::default(),
        )
    }];
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(
            bounds(1),
            &mismatched,
            &traces
        ),
        Err(CompactAuthorityAccountedRetainedStateError::PopulationShapeMismatch)
    );

    let holder_without_binding = [phase_population(
        &traces,
        CompactAuthorityAccountedRetainedStatePhase::Closed,
        1,
        BindingQuiescence {
            active: 1,
            ..BindingQuiescence::default()
        },
    )];
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(
            bounds(1),
            &holder_without_binding,
            &traces
        ),
        Err(CompactAuthorityAccountedRetainedStateError::HolderWithoutBinding)
    );

    let mut reordered = traces.clone();
    reordered[0].phases.swap(1, 2);
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(bounds(0), &[], &reordered),
        Err(CompactAuthorityAccountedRetainedStateError::PhaseOrder)
    );
    assert_eq!(traces, before);
}

#[test]
fn declaration_identity_proof_and_work_mutations_are_typed() {
    let store = store(407);
    let text = published_text(&store, 6);
    let traces = traces(407, 1, &text);

    let mut candidate_order = traces.clone();
    candidate_order.swap(0, 1);
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(
            bounds(0),
            &[],
            &candidate_order,
        ),
        Err(CompactAuthorityAccountedRetainedStateError::CandidateOrder)
    );

    let mut policy = traces.clone();
    let heap_policy = policy[2].phases[0].state.policy;
    policy[0].phases[0].state.policy = heap_policy;
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(bounds(0), &[], &policy,),
        Err(CompactAuthorityAccountedRetainedStateError::PolicyMismatch)
    );

    let mut table_identity = traces.clone();
    table_identity[0].phases[1].state.id = table_id(999, 999);
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(
            bounds(0),
            &[],
            &table_identity,
        ),
        Err(CompactAuthorityAccountedRetainedStateError::TraceIdentityChanged)
    );

    let mut limits_changed = traces.clone();
    limits_changed[0].phases[1].state.limits.max_routes -= 1;
    assert!(limits_changed[0].phases[1].conserves());
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(
            bounds(0),
            &[],
            &limits_changed,
        ),
        Err(CompactAuthorityAccountedRetainedStateError::TraceIdentityChanged)
    );

    let mut layout_changed = traces.clone();
    layout_changed[0].phases[1]
        .accounted_retained_state
        .layout
        .table_handle_owner_bytes += 1;
    assert!(layout_changed[0].phases[1].conserves());
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(
            bounds(0),
            &[],
            &layout_changed,
        ),
        Err(CompactAuthorityAccountedRetainedStateError::TraceIdentityChanged)
    );

    let mut proof = traces.clone();
    proof[0].phases[1].accounted_retained_state_conserves = false;
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(bounds(0), &[], &proof,),
        Err(CompactAuthorityAccountedRetainedStateError::ProofDoesNotConserve)
    );

    let mut candidate_work = traces.clone();
    candidate_work[1].phases[1].state.free_list_len += 1;
    assert!(candidate_work[1].phases[1].conserves());
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(
            bounds(0),
            &[],
            &candidate_work,
        ),
        Err(CompactAuthorityAccountedRetainedStateError::CandidateWorkMismatch)
    );
}

#[derive(Clone, Copy)]
enum RetainedCapacityField {
    SegmentOwner,
    Slot,
    FreeSlot,
    Route,
}

fn shift_early_retained_capacity(
    traces: &mut [CompactAuthorityAccountedRetainedStateTrace; 3],
    field: RetainedCapacityField,
) {
    for phase in
        &mut traces[0].phases[..=phase_index(CompactAuthorityAccountedRetainedStatePhase::Reloaded)]
    {
        let shared = &mut phase.accounted_retained_state.shared;
        match field {
            RetainedCapacityField::SegmentOwner => {
                shared.segment_owner_capacity_bytes += 1;
                shared.route_capacity_bytes -= 1;
            }
            RetainedCapacityField::Slot => {
                shared.slot_capacity_bytes += 1;
                shared.route_capacity_bytes -= 1;
            }
            RetainedCapacityField::FreeSlot => {
                shared.free_slot_capacity_bytes += 1;
                shared.route_capacity_bytes -= 1;
            }
            RetainedCapacityField::Route => {
                shared.route_capacity_bytes += 1;
                shared.free_slot_capacity_bytes -= 1;
            }
        }
        assert!(phase.conserves());
    }
}

#[test]
fn every_retained_capacity_regression_is_rejected_independently() {
    let store = store(408);
    let text = published_text(&store, 7);
    let traces = traces(408, 1, &text);

    for field in [
        RetainedCapacityField::SegmentOwner,
        RetainedCapacityField::Slot,
        RetainedCapacityField::FreeSlot,
        RetainedCapacityField::Route,
    ] {
        let mut regressed = traces.clone();
        shift_early_retained_capacity(&mut regressed, field);
        assert_eq!(
            capture_compact_authority_accounted_retained_state_tournament(
                bounds(0),
                &[],
                &regressed,
            ),
            Err(CompactAuthorityAccountedRetainedStateError::TraceRegressed)
        );
    }
}

#[test]
fn hard_population_row_cap_rejects_invalid_bounds() {
    let store = store(409);
    let text = published_text(&store, 8);
    let traces = traces(409, 1, &text);
    let invalid = CompactAuthorityAccountedRetainedStateBounds {
        max_population_rows: MAX_COMPACT_AUTHORITY_ACCOUNTED_RETAINED_STATE_POPULATIONS + 1,
        max_vm_population: 0,
        max_live_holders_per_vm: 0,
    };
    assert_eq!(
        capture_compact_authority_accounted_retained_state_tournament(invalid, &[], &traces),
        Err(CompactAuthorityAccountedRetainedStateError::InvalidBounds)
    );
}
