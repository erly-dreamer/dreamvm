//! RA-6 running-register storage comparison over real pinned BEAM facts.

#![cfg(feature = "register-storage-tournament")]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, CompilerExecutionIr, DreamModule, Register, StatepointRoots, lower};
use dreamvm_jit_cranelift::{
    JitCompiler, JitCurrentNativeObservationPacket, NativeDiagnosticBatch, RegisterBoundaryKind,
    RegisterBoundaryReplayPhase, RegisterDensityPopulation, RegisterDensityRelationship,
    RegisterRootRewriteCapability, RegisterStorageCandidate, RegisterStorageTournamentPacket,
    RegisterStorageUnavailable, run_register_storage_tournament, static_artifact_key,
};
use dreamvm_loader::parse_beam;
use dreamvm_native_code::{
    Fingerprint, NativeFunctionIdentity, NativeFunctionRole, RuntimeIdentity,
};
use dreamvm_term::{AtomIndex, Term};

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("intern fixture atom")
    }
}

struct TournamentFixture {
    module: DreamModule,
    function: AtomIndex,
    bifs: Arc<BifTable>,
    execution: CompilerExecutionIr,
    current: JitCurrentNativeObservationPacket,
    packet: RegisterStorageTournamentPacket,
}

#[derive(Debug, PartialEq, Eq)]
struct ExpectedStaticWork {
    hot_loads: u64,
    hot_stores: u64,
    inline_loads: u64,
    inline_stores: u64,
    cold_loads: u64,
    cold_stores: u64,
    cache_hits: u64,
    cache_misses: u64,
    post_boundary_reloads: u64,
    rewritten_x: u64,
    rewritten_y: u64,
}

#[derive(Clone, Copy)]
struct ExpectedControlWork {
    bank_hot: [u64; 2],
    bank_cold: [u64; 2],
    cache_hot: [u64; 2],
    cache_cold: [u64; 2],
    cache_hits: u64,
    cache_misses: u64,
    cache_reloads: u64,
    rewritten: [u64; 2],
}

fn assert_static_work(
    observed: &TournamentFixture,
    candidate: RegisterStorageCandidate,
    expected: ExpectedStaticWork,
) {
    let work = &observed.packet.candidate(candidate).work;
    assert_eq!(
        ExpectedStaticWork {
            hot_loads: work.scheduler_hot_x_loads,
            hot_stores: work.scheduler_hot_x_stores,
            inline_loads: work.process_inline_x_loads,
            inline_stores: work.process_inline_x_stores,
            cold_loads: work.pooled_cold_x_loads,
            cold_stores: work.pooled_cold_x_stores,
            cache_hits: work.cache_hits,
            cache_misses: work.cache_misses,
            post_boundary_reloads: work.cache_reloads_after_boundary,
            rewritten_x: work.modeled_root_rewrite_x_words,
            rewritten_y: work.modeled_root_rewrite_y_words,
        },
        expected
    );
}

fn observation_key(module: &DreamModule) -> dreamvm_native_code::PersistentArtifactKey {
    static_artifact_key(
        module.metadata.source_identity,
        RuntimeIdentity {
            otp_release: "29".to_owned(),
            runtime_profile: "register-storage-tournament-test".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: Fingerprint::new([0xb1; 32]),
            bif_abi: Fingerprint::new([0xb2; 32]),
        },
    )
    .expect("real fixture admits a persistent comparison key")
}

fn fixture(name: &str, function_name: &str, arity: u32, vm_domain: u64) -> TournamentFixture {
    let atoms = AtomTable::default();
    let bifs = Arc::new(BifTable::new());
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).expect("parse fixture BEAM");
    let module = lower(&repr, &TableLowerer(&atoms), bifs.as_ref()).expect("lower fixture BEAM");
    let function = module
        .functions
        .iter()
        .find(|function| function.name.atom().as_str() == function_name && function.arity == arity)
        .expect("fixture function");
    let function_atom = function.name.clone();
    let execution = module
        .analyze_function(function)
        .expect("semantic function facts")
        .compiler_execution_ir();
    let selected = NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry);
    let mut diagnostics = NativeDiagnosticBatch::new(selected, &observation_key(&module));
    let mut compiler = JitCompiler::new(Arc::clone(&bifs)).expect("JIT compiler");
    let _compiled = compiler
        .compile_function_with_diagnostics(&module, function_atom.clone(), arity, &mut diagnostics)
        .expect("diagnostic compile");
    let current = diagnostics
        .current_native_observation_packet(&module, &execution)
        .expect("current-native packet");
    let packet = run_register_storage_tournament(&module, &execution, &current, vm_domain)
        .expect("register-storage tournament");
    TournamentFixture {
        module,
        function: function_atom,
        bifs,
        execution,
        current,
        packet,
    }
}

#[test]
fn control_packets_preserve_canonical_facts_and_current_native_provenance() {
    for (name, function, arity) in [
        ("jit_bitmatch", "sum32", 2),
        ("lattice_loop", "run", 2),
        ("subsys_counters", "add_loop", 2),
    ] {
        let observed = fixture(name, function, arity, 1);
        let expected_actions = observed.execution.actions().cloned().collect::<Vec<_>>();
        let expected_effects = observed
            .execution
            .instructions()
            .iter()
            .flat_map(|node| {
                node.effects()
                    .iter()
                    .copied()
                    .map(move |effect| (node.source, effect))
            })
            .collect::<Vec<_>>();

        assert_eq!(observed.packet.actions, expected_actions);
        assert_eq!(
            observed
                .packet
                .effects
                .iter()
                .map(|effect| (effect.source, effect.effect))
                .collect::<Vec<_>>(),
            expected_effects
        );
        assert_eq!(
            observed
                .packet
                .statepoints
                .iter()
                .map(|mask| mask.statepoint.clone())
                .collect::<Vec<_>>(),
            observed.current.semantic_statepoints
        );
        assert_eq!(observed.packet.identity, observed.current.identity);
        let expected_unresolved = if name == "jit_bitmatch" { 3 } else { 0 };
        assert_eq!(
            observed.execution.unresolved_outcomes().len() as u64,
            expected_unresolved
        );
        assert_eq!(observed.packet.unresolved_outcomes, expected_unresolved);
        assert_eq!(observed.packet.current.process_x_home_words, 1_024);
        assert_eq!(observed.packet.current.process_x_home_bytes, 8_192);
        assert_eq!(observed.packet.current.interpreter_initial_x_words, 16);
        assert_eq!(observed.packet.current.interpreter_initial_x_bytes, 128);
        let current_owner_bytes = std::mem::size_of::<Vec<Term>>() as u64;
        assert_eq!(
            observed.packet.current.process_x_home_owner_bytes,
            current_owner_bytes
        );
        assert_eq!(
            observed.packet.current.process_x_home_attributed_bytes,
            8_192 + current_owner_bytes
        );
        assert_eq!(
            observed
                .packet
                .current
                .interpreter_initial_x_attributed_bytes,
            128 + current_owner_bytes
        );
        assert_eq!(observed.packet.current.scratch_y_home_words, 256);
        assert_eq!(observed.packet.current.scratch_y_home_bytes, 2_048);
        assert_eq!(observed.packet.current.scratch_continuation_words, 8_192);
        assert_eq!(observed.packet.current.scratch_continuation_bytes, 65_536);
        assert!(observed.packet.conserves());
        assert_eq!(
            observed
                .packet
                .boundary_schedule
                .iter()
                .map(|site| site.replay_ordinal)
                .collect::<Vec<_>>(),
            (0..observed.packet.boundary_schedule.len() as u64).collect::<Vec<_>>()
        );
        assert_eq!(
            observed.packet.boundary_schedule[0].phase,
            RegisterBoundaryReplayPhase::Entry
        );
        for candidate in &observed.packet.candidates {
            assert_eq!(
                candidate
                    .work
                    .boundaries
                    .iter()
                    .map(|work| work.sites)
                    .sum::<u64>(),
                observed.packet.boundary_schedule.len() as u64
            );
        }
    }
}

#[test]
fn source_ordered_rewrite_forces_publication_reload_and_cache_miss() {
    let observed = fixture("jit_bitmatch", "sum32", 2, 1);
    let statepoint = observed
        .packet
        .statepoints
        .iter()
        .find(|mask| mask.statepoint.source.offset.index() == 5)
        .expect("offset 5 statepoint");
    assert!(statepoint.exact_x_roots.contains(&0));
    assert!(observed.execution.instructions().iter().any(|node| {
        node.source.offset.index() < 5 && node.term_definitions().contains(&Register::X(0))
    }));
    assert!(observed.execution.instructions().iter().any(|node| {
        node.source.offset.index() > 5 && node.term_uses().contains(&Register::X(0))
    }));

    let scheduled = observed
        .packet
        .boundary_schedule
        .iter()
        .find(|site| {
            site.instruction_source
                .is_some_and(|source| source.offset.index() == 5)
                && site.kind == RegisterBoundaryKind::GarbageCollection
        })
        .expect("source-ordered rewriting statepoint");
    assert_eq!(
        scheduled.rewrite_capability,
        RegisterRootRewriteCapability::MayRewrite
    );
    assert_eq!(
        scheduled.phase,
        RegisterBoundaryReplayPhase::AfterLogicalInstructionAccesses
    );

    let bank = observed
        .packet
        .candidate(RegisterStorageCandidate::SchedulerBankCompactSpill);
    let inline = observed
        .packet
        .candidate(RegisterStorageCandidate::ProcessInlinePooledOverflow);
    let cache = observed
        .packet
        .candidate(RegisterStorageCandidate::HybridDirtySchedulerCache);
    assert!(bank.work.modeled_root_rewrite_x_words > 0);
    assert_eq!(
        bank.work.modeled_root_rewrite_x_words,
        inline.work.modeled_root_rewrite_x_words
    );
    assert_eq!(
        bank.work.modeled_root_rewrite_x_words,
        cache.work.modeled_root_rewrite_x_words
    );
    assert!(
        bank.work
            .boundary(RegisterBoundaryKind::GarbageCollection)
            .reloaded_x_words
            > 0
    );
    assert!(cache.work.cache_reloads_after_boundary > 0);
    assert!(cache.work.cache_misses > cache.work.cache_reloads_after_boundary);
    assert_eq!(bank.work.replay_checksum, inline.work.replay_checksum);
    assert_eq!(bank.work.replay_checksum, cache.work.replay_checksum);
}

#[test]
fn retained_controls_match_the_documented_static_work_packet() {
    let cases = [
        (
            "jit_bitmatch",
            "sum32",
            2,
            ExpectedControlWork {
                bank_hot: [32, 19],
                bank_cold: [14, 23],
                cache_hot: [14, 12],
                cache_cold: [7, 5],
                cache_hits: 2,
                cache_misses: 7,
                cache_reloads: 5,
                rewritten: [12, 0],
            },
        ),
        (
            "lattice_loop",
            "run",
            2,
            ExpectedControlWork {
                bank_hot: [38, 22],
                bank_cold: [16, 27],
                cache_hot: [17, 14],
                cache_cold: [8, 6],
                cache_hits: 3,
                cache_misses: 8,
                cache_reloads: 6,
                rewritten: [14, 0],
            },
        ),
        (
            "subsys_counters",
            "add_loop",
            2,
            ExpectedControlWork {
                bank_hot: [21, 16],
                bank_cold: [10, 12],
                cache_hot: [15, 9],
                cache_cold: [3, 6],
                cache_hits: 6,
                cache_misses: 3,
                cache_reloads: 2,
                rewritten: [8, 4],
            },
        ),
    ];
    for (name, function, arity, expected) in cases {
        let observed = fixture(name, function, arity, 1);
        assert_static_work(
            &observed,
            RegisterStorageCandidate::SchedulerBankCompactSpill,
            ExpectedStaticWork {
                hot_loads: expected.bank_hot[0],
                hot_stores: expected.bank_hot[1],
                inline_loads: 0,
                inline_stores: 0,
                cold_loads: expected.bank_cold[0],
                cold_stores: expected.bank_cold[1],
                cache_hits: 0,
                cache_misses: 0,
                post_boundary_reloads: 0,
                rewritten_x: expected.rewritten[0],
                rewritten_y: expected.rewritten[1],
            },
        );
        let logical = &observed
            .packet
            .candidate(RegisterStorageCandidate::ProcessInlinePooledOverflow)
            .work;
        assert_static_work(
            &observed,
            RegisterStorageCandidate::ProcessInlinePooledOverflow,
            ExpectedStaticWork {
                hot_loads: 0,
                hot_stores: 0,
                inline_loads: logical.logical_x_loads,
                inline_stores: logical.logical_x_stores,
                cold_loads: 0,
                cold_stores: 0,
                cache_hits: 0,
                cache_misses: 0,
                post_boundary_reloads: 0,
                rewritten_x: expected.rewritten[0],
                rewritten_y: expected.rewritten[1],
            },
        );
        assert_static_work(
            &observed,
            RegisterStorageCandidate::HybridDirtySchedulerCache,
            ExpectedStaticWork {
                hot_loads: expected.cache_hot[0],
                hot_stores: expected.cache_hot[1],
                inline_loads: 0,
                inline_stores: 0,
                cold_loads: expected.cache_cold[0],
                cold_stores: expected.cache_cold[1],
                cache_hits: expected.cache_hits,
                cache_misses: expected.cache_misses,
                post_boundary_reloads: expected.cache_reloads,
                rewritten_x: expected.rewritten[0],
                rewritten_y: expected.rewritten[1],
            },
        );
    }
}

#[test]
fn real_pressure_fixture_crosses_inline_and_dirty_cache_extents() {
    let over8 = fixture("register_storage_pressure", "over8", 9, 1);
    assert_eq!(over8.packet.logical_x_extent_words, 9);
    assert_eq!(over8.packet.suspension_spill_words, 9);
    assert_eq!(over8.packet.statepoints.len(), 1);
    assert_eq!(
        over8.packet.statepoints[0].statepoint.roots,
        StatepointRoots::LiveXPrefix(9)
    );
    assert_eq!(
        over8.packet.statepoints[0].exact_x_roots,
        (0..9).collect::<Vec<_>>()
    );
    let over8_inline = over8
        .packet
        .candidate(RegisterStorageCandidate::ProcessInlinePooledOverflow);
    assert_eq!(over8_inline.memory.running_pool_words, 1);
    assert!(over8_inline.work.direct_pooled_x_loads > 0);

    let over16 = fixture("register_storage_pressure", "over16", 17, 2);
    assert_eq!(over16.packet.logical_x_extent_words, 17);
    assert_eq!(over16.packet.suspension_spill_words, 17);
    assert_eq!(over16.packet.statepoints.len(), 1);
    assert_eq!(
        over16.packet.statepoints[0].statepoint.roots,
        StatepointRoots::LiveXPrefix(17)
    );
    assert_eq!(
        over16.packet.statepoints[0].exact_x_roots,
        (0..17).collect::<Vec<_>>()
    );
    assert_eq!(
        over16.packet.statepoints[0].x_mask_words,
        vec![(1_u64 << 17) - 1]
    );
    let over16_inline = over16
        .packet
        .candidate(RegisterStorageCandidate::ProcessInlinePooledOverflow);
    let over16_cache = over16
        .packet
        .candidate(RegisterStorageCandidate::HybridDirtySchedulerCache);
    assert_eq!(over16_inline.memory.running_pool_words, 9);
    assert!(over16_inline.work.direct_pooled_x_loads > 0);
    assert_eq!(over16_cache.memory.running_pool_words, 17);
    assert!(over16_cache.work.direct_pooled_x_loads > 0);
    assert!(over16_cache.work.cache_misses > 0);
    assert!(over16_cache.work.dirty_bit_tests > 0);
    assert!(over16_cache.work.activation_exit_fork_sites > 0);
    assert_eq!(over16_cache.work.activation_exit_fork_invalidated_words, 16);

    for observed in [&over8, &over16] {
        let args = (0..observed.packet.identity.arity())
            .map(|value| Term::int(i64::from(value)))
            .collect::<Vec<_>>();
        let expected = Term::tuple(args.clone());
        let before = dreamvm_interp::call_function(
            &observed.module,
            observed.function.clone(),
            &args,
            observed.bifs.as_ref(),
        )
        .expect("independent interpreter result before shadow observation");
        assert_eq!(before, expected);
        let after = dreamvm_interp::call_function(
            &observed.module,
            observed.function.clone(),
            &args,
            observed.bifs.as_ref(),
        )
        .expect("independent interpreter result after shadow observation");
        assert_eq!(after, expected);
    }
}

#[test]
fn density_charges_process_seams_pool_slots_and_scheduler_ownership() {
    let observed = fixture("register_storage_pressure", "over16", 17, 1);
    let bank = observed
        .packet
        .candidate(RegisterStorageCandidate::SchedulerBankCompactSpill);
    let inline = observed
        .packet
        .candidate(RegisterStorageCandidate::ProcessInlinePooledOverflow);
    let cache = observed
        .packet
        .candidate(RegisterStorageCandidate::HybridDirtySchedulerCache);

    assert!(bank.memory.interpreter_shadow_process_layout_bytes > 0);
    assert_eq!(
        bank.memory.interpreter_shadow_process_layout_bytes,
        bank.memory.selected_suspended_process_layout_bytes
    );
    assert!(
        inline.memory.interpreter_shadow_process_layout_bytes
            > bank.memory.interpreter_shadow_process_layout_bytes
    );
    assert_eq!(
        cache.memory.interpreter_shadow_process_layout_bytes,
        bank.memory.interpreter_shadow_process_layout_bytes
    );
    assert_eq!(bank.memory.scheduler_ownership, "per_vm_scheduler");
    assert_eq!(bank.memory.pool_synchronization, "unmodeled");
    assert!(
        observed
            .packet
            .unavailable
            .contains(&RegisterStorageUnavailable::PoolSynchronization)
    );
    assert!(
        observed
            .packet
            .unavailable
            .contains(&RegisterStorageUnavailable::RemotePoolReleaseRouting)
    );
    assert!(
        observed
            .packet
            .unavailable
            .contains(&RegisterStorageUnavailable::InterpreterProcessXExtentDistribution)
    );

    for candidate in [bank, inline, cache] {
        for processes in [10_000_u64, 100_000] {
            let interpreter_shadow = candidate
                .memory
                .densities
                .iter()
                .find(|density| {
                    density.population == RegisterDensityPopulation::InterpreterOnlyShadow
                        && density.processes == processes
                })
                .expect("interpreter-only shadow density");
            let suspended = candidate
                .memory
                .densities
                .iter()
                .find(|density| {
                    density.population
                        == RegisterDensityPopulation::SelectedFunctionSuspendedReplacement
                        && density.processes == processes
                })
                .expect("selected-function suspended density");
            assert_eq!(
                interpreter_shadow.relationship,
                RegisterDensityRelationship::AdditiveToCurrentInterpreter
            );
            assert_eq!(interpreter_shadow.retained_pool_slots, 0);
            assert_eq!(
                interpreter_shadow.per_vm_pool_bytes,
                interpreter_shadow.per_vm_pool_control_bytes
            );
            assert_eq!(
                interpreter_shadow.current_control_x_payload_bytes,
                128 * processes
            );
            assert_eq!(
                interpreter_shadow.effective_attributed_bytes,
                interpreter_shadow.candidate_attributed_bytes
                    + interpreter_shadow.current_control_x_attributed_bytes
            );
            assert_eq!(
                suspended.relationship,
                RegisterDensityRelationship::ReplacesCurrentXStorage
            );
            assert_eq!(suspended.retained_pool_slots, processes);
            assert_eq!(
                suspended.per_vm_pool_slot_metadata_bytes,
                candidate.memory.retained_pool_slot_metadata_bytes * processes
            );
            assert_eq!(
                suspended.per_vm_pool_bytes,
                suspended.per_vm_pool_control_bytes + suspended.per_vm_pool_slot_metadata_bytes
            );
            assert_eq!(suspended.current_control_x_payload_bytes, 8_192 * processes);
            let current_owner_bytes = std::mem::size_of::<Vec<Term>>() as u64;
            assert_eq!(
                suspended.current_control_x_owner_bytes,
                current_owner_bytes * processes
            );
            assert_eq!(
                suspended.current_control_x_attributed_bytes,
                (8_192 + current_owner_bytes) * processes
            );
            assert_eq!(
                suspended.candidate_attributed_bytes,
                suspended.process_layout_bytes
                    + suspended.process_cold_payload_bytes
                    + suspended.per_vm_pool_bytes
                    + suspended.per_vm_scheduler_bytes
            );
            assert_eq!(
                suspended.effective_attributed_bytes,
                suspended.candidate_attributed_bytes
            );
        }
    }

    if cfg!(target_pointer_width = "64") {
        assert_eq!(bank.memory.interpreter_shadow_process_layout_bytes, 24);
        assert_eq!(inline.memory.interpreter_shadow_process_layout_bytes, 88);
        assert_eq!(cache.memory.interpreter_shadow_process_layout_bytes, 24);
        assert_eq!(bank.memory.per_scheduler_hot_layout_bytes, 8_200);
        assert_eq!(inline.memory.per_scheduler_hot_layout_bytes, 0);
        assert_eq!(cache.memory.per_scheduler_hot_layout_bytes, 144);
        assert_eq!(bank.memory.per_vm_pool_control_bytes, 4_136);
        assert_eq!(bank.memory.retained_pool_slot_metadata_bytes, 40);

        for (candidate, shadow, suspended) in [
            (bank, [1_796_936, 17_636_936], [2_036_936, 20_036_936]),
            (inline, [2_404_136, 24_004_136], [2_004_136, 20_004_136]),
            (cache, [1_764_712, 17_604_712], [2_004_712, 20_004_712]),
        ] {
            for (index, processes) in [10_000_u64, 100_000].into_iter().enumerate() {
                let interpreter_shadow = candidate
                    .memory
                    .densities
                    .iter()
                    .find(|density| {
                        density.population == RegisterDensityPopulation::InterpreterOnlyShadow
                            && density.processes == processes
                    })
                    .expect("interpreter-only shadow density");
                let replacement = candidate
                    .memory
                    .densities
                    .iter()
                    .find(|density| {
                        density.population
                            == RegisterDensityPopulation::SelectedFunctionSuspendedReplacement
                            && density.processes == processes
                    })
                    .expect("selected-function suspended density");
                assert_eq!(interpreter_shadow.effective_attributed_bytes, shadow[index]);
                assert_eq!(replacement.effective_attributed_bytes, suspended[index]);
            }
        }
    }
}

#[test]
fn vm_domain_zero_is_rejected_before_shadow_storage_runs() {
    let observed = fixture("register_storage_pressure", "over8", 9, 1);
    assert!(
        run_register_storage_tournament(
            &observed.module,
            &observed.execution,
            &observed.current,
            0,
        )
        .is_err()
    );
}

#[test]
fn conservation_rejects_denominator_drift_but_allows_candidate_specific_work() {
    let observed = fixture("jit_bitmatch", "sum32", 2, 1);

    let mut logical_drift = observed.packet.clone();
    logical_drift.candidates[1].work.logical_x_loads += 1;
    assert!(!logical_drift.conserves());

    let mut boundary_drift = observed.packet.clone();
    boundary_drift.candidates[1].work.boundaries[0].exact_mask_sites += 1;
    assert!(!boundary_drift.conserves());

    let mut physical_difference = observed.packet;
    physical_difference.candidates[1].work.boundaries[0].synchronized_x_words += 1;
    assert!(physical_difference.conserves());
}
