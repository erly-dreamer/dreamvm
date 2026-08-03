//! Print the deterministic RA-6 register-storage shadow packet.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_jit_cranelift::{
    JitCompiler, NativeDiagnosticBatch, RegisterStorageCandidate, run_register_storage_tournament,
    static_artifact_key,
};
use dreamvm_loader::parse_beam;
use dreamvm_native_code::{
    Fingerprint, NativeFunctionIdentity, NativeFunctionRole, RuntimeIdentity,
};
use dreamvm_term::AtomIndex;

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("intern fixture atom")
    }
}

fn fixture_module(name: &str, atoms: &AtomTable, bifs: &BifTable) -> DreamModule {
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).expect("parse fixture BEAM");
    lower(&repr, &TableLowerer(atoms), bifs).expect("lower fixture BEAM")
}

fn observation_key(module: &DreamModule) -> dreamvm_native_code::PersistentArtifactKey {
    static_artifact_key(
        module.metadata.source_identity,
        RuntimeIdentity {
            otp_release: "29".to_owned(),
            runtime_profile: "register-storage-tournament".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: Fingerprint::new([0xa1; 32]),
            bif_abi: Fingerprint::new([0xa2; 32]),
        },
    )
    .expect("real fixture admits a persistent comparison key")
}

fn main() {
    let atoms = AtomTable::default();
    let bifs = Arc::new(BifTable::new());
    let fixtures = [
        ("jit_bitmatch", "sum32", 2),
        ("lattice_loop", "run", 2),
        ("subsys_counters", "add_loop", 2),
        ("register_storage_pressure", "over8", 9),
        ("register_storage_pressure", "over16", 17),
    ];

    for (fixture, function_name, arity) in fixtures {
        let module = fixture_module(fixture, &atoms, &bifs);
        let function = module
            .functions
            .iter()
            .find(|function| {
                function.name.atom().as_str() == function_name && function.arity == arity
            })
            .expect("fixture function");
        let execution = module
            .analyze_function(function)
            .expect("semantic function facts")
            .compiler_execution_ir();
        let selected = NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry);
        let mut diagnostics = NativeDiagnosticBatch::new(selected, &observation_key(&module));
        let mut compiler = JitCompiler::new(Arc::clone(&bifs)).expect("JIT compiler");
        let _compiled = compiler
            .compile_function_with_diagnostics(
                &module,
                function.name.clone(),
                function.arity,
                &mut diagnostics,
            )
            .expect("diagnostic compile");
        let current = diagnostics
            .current_native_observation_packet(&module, &execution)
            .expect("current-native packet");
        let packet = run_register_storage_tournament(&module, &execution, &current, 1)
            .expect("register-storage tournament");

        println!(
            "fixture={fixture} function={function_name}/{arity} replay_semantics={} instructions={} reachable={} actions={} effects={} statepoints={} x_extent_words={} y_extent_words={} exact_continuation_x_words={} fallback_x_words={} suspension_spill_words={} current_initial_x_words={} current_initial_x_bytes={} current_initial_x_attributed_bytes={} current_x_owner_bytes={} current_native_x_payload_bytes={} current_native_x_attributed_bytes={} current_publications={} conserves={}",
            packet.replay_semantics,
            packet.canonical_execution_instructions,
            packet.reachable_execution_instructions,
            packet.actions.len(),
            packet.effects.len(),
            packet.statepoints.len(),
            packet.logical_x_extent_words,
            packet.logical_y_extent_words,
            packet.exact_continuation_x_words,
            packet.conservative_fallback_x_words,
            packet.suspension_spill_words,
            packet.current.interpreter_initial_x_words,
            packet.current.interpreter_initial_x_bytes,
            packet.current.interpreter_initial_x_attributed_bytes,
            packet.current.process_x_home_owner_bytes,
            packet.current.process_x_home_bytes,
            packet.current.process_x_home_attributed_bytes,
            packet.current.partial_publications.len(),
            packet.conserves(),
        );

        for node in execution
            .instructions()
            .iter()
            .filter(|node| node.is_reachable())
        {
            println!(
                "node fixture={fixture} function={function_name}/{arity} offset={} uses={:?} definitions={:?}",
                node.source.offset.index(),
                node.term_uses(),
                node.term_definitions(),
            );
        }

        for mask in &packet.statepoints {
            println!(
                "statepoint fixture={fixture} function={function_name}/{arity} offset={} subsite={:?} reason={:?} root_contract={:?} exact_x_roots={} exact_y_roots={} mask_words={} backend_dataflow_unavailable={}",
                mask.statepoint.source.offset.index(),
                mask.statepoint.subsite,
                mask.statepoint.reason,
                mask.statepoint.roots,
                mask.exact_x_roots.len(),
                mask.exact_y_roots.len(),
                mask.synchronization_mask_words(),
                mask.backend_dataflow_unavailable,
            );
        }
        for boundary in &packet.boundary_schedule {
            println!(
                "schedule fixture={fixture} function={function_name}/{arity} ordinal={} kind={} instruction_source={:?} native_source={:?} subsite={:?} phase={:?} rewrite={:?}",
                boundary.replay_ordinal,
                boundary.kind.name(),
                boundary.instruction_source,
                boundary.native_source,
                boundary.subsite,
                boundary.phase,
                boundary.rewrite_capability,
            );
        }

        for candidate in RegisterStorageCandidate::ALL {
            let candidate_packet = packet.candidate(candidate);
            let work = &candidate_packet.work;
            let memory = &candidate_packet.memory;
            println!(
                "candidate fixture={fixture} function={function_name}/{arity} candidate={} verdict={:?} logical_x_loads={} logical_x_stores={} logical_y_loads={} logical_y_stores={} scheduler_hot_loads={} scheduler_hot_stores={} inline_loads={} inline_stores={} pooled_loads={} pooled_stores={} direct_pooled_loads={} direct_pooled_stores={} cache_tests={} cache_hits={} cache_misses={} cache_fills={} cache_reloads_after_boundary={} exit_fork_sites={} exit_fork_invalidated_words={} dirty_tests={} dirty_sets={} dirty_clears={} modeled_rewrite_x_words={} modeled_rewrite_y_words={} pool_lookups={} allocations={} reuses={} releases={} allocated_words={} compacted_words={} interpreter_shadow_process_bytes={} selected_suspended_process_bytes={} inline_payload_bytes={} spill_words={} running_pool_words={} per_scheduler_bytes={} per_vm_pool_control_bytes={} pool_slot_metadata_bytes={} ownership_seam={} current_x_dependency={} pool_ownership={} pool_synchronization={} pool_lookup_strategy={}",
                candidate.name(),
                candidate_packet.verdict,
                work.logical_x_loads,
                work.logical_x_stores,
                work.logical_y_loads,
                work.logical_y_stores,
                work.scheduler_hot_x_loads,
                work.scheduler_hot_x_stores,
                work.process_inline_x_loads,
                work.process_inline_x_stores,
                work.pooled_cold_x_loads,
                work.pooled_cold_x_stores,
                work.direct_pooled_x_loads,
                work.direct_pooled_x_stores,
                work.cache_validity_tests,
                work.cache_hits,
                work.cache_misses,
                work.cache_fills,
                work.cache_reloads_after_boundary,
                work.activation_exit_fork_sites,
                work.activation_exit_fork_invalidated_words,
                work.dirty_bit_tests,
                work.dirty_bit_sets,
                work.dirty_bit_clears,
                work.modeled_root_rewrite_x_words,
                work.modeled_root_rewrite_y_words,
                work.pool_size_class_lookups,
                work.pool_allocations,
                work.pool_reuses,
                work.pool_releases,
                work.allocated_payload_words,
                work.compacted_payload_words,
                memory.interpreter_shadow_process_layout_bytes,
                memory.selected_suspended_process_layout_bytes,
                memory.process_inline_x_payload_bytes,
                memory.suspension_spill_words,
                memory.running_pool_words,
                memory.per_scheduler_hot_layout_bytes,
                memory.per_vm_pool_control_bytes,
                memory.retained_pool_slot_metadata_bytes,
                memory.process_ownership_seam,
                memory.current_x_storage_dependency,
                memory.pool_ownership,
                memory.pool_synchronization,
                memory.pool_lookup_strategy,
            );
            for density in &memory.densities {
                println!(
                    "density fixture={fixture} function={function_name}/{arity} candidate={} population={:?} relationship={:?} processes={} process_layout_bytes={} cold_payload_bytes={} retained_pool_slots={} per_vm_pool_control_bytes={} per_vm_pool_slot_metadata_bytes={} per_vm_pool_bytes={} per_vm_scheduler_bytes={} candidate_attributed_bytes={} effective_attributed_bytes={} allocations={} current_control_x_owner_bytes={} current_control_x_payload_bytes={} current_control_x_attributed_bytes={}",
                    candidate.name(),
                    density.population,
                    density.relationship,
                    density.processes,
                    density.process_layout_bytes,
                    density.process_cold_payload_bytes,
                    density.retained_pool_slots,
                    density.per_vm_pool_control_bytes,
                    density.per_vm_pool_slot_metadata_bytes,
                    density.per_vm_pool_bytes,
                    density.per_vm_scheduler_bytes,
                    density.candidate_attributed_bytes,
                    density.effective_attributed_bytes,
                    density.first_touch_allocations,
                    density.current_control_x_owner_bytes,
                    density.current_control_x_payload_bytes,
                    density.current_control_x_attributed_bytes,
                );
            }
            for boundary in &work.boundaries {
                if boundary.sites == 0 {
                    continue;
                }
                println!(
                    "boundary fixture={fixture} function={function_name}/{arity} candidate={} kind={} sites={} exact_masks={} fallback_masks={} mask_words={} exact_x_roots={} exact_y_roots={} fallback_x_words={} fallback_y_words={} rewrite_sites={} conservative_rewrite_sites={} synchronized_x_words={} reloaded_x_words={} cache_invalidations={}",
                    candidate.name(),
                    boundary.kind.name(),
                    boundary.sites,
                    boundary.exact_mask_sites,
                    boundary.conservative_fallback_sites,
                    boundary.synchronization_mask_words,
                    boundary.exact_x_root_words,
                    boundary.exact_y_root_words,
                    boundary.conservative_x_words,
                    boundary.conservative_y_words,
                    boundary.root_rewrite_sites,
                    boundary.conservative_root_rewrite_sites,
                    boundary.synchronized_x_words,
                    boundary.reloaded_x_words,
                    boundary.cache_invalidations,
                );
            }
        }
    }
}
