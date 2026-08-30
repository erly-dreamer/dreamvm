//! Current-mechanism JIT code observation at an isolated process boundary.

#![cfg(feature = "test-observability")]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    BsMatchProofGap, BsMatchRemainingProof, DreamModule, FunctionIr, Instruction,
    InstructionOffset, InstructionSubsite, InternalSiteProofGap, Label, LabelOffsets,
    StatepointReason, StatepointRoots, UnresolvedOutcomeProof, lower,
};
#[cfg(feature = "unsafe-jit")]
use dreamvm_jit_cranelift::leaf_jit_factory;
use dreamvm_jit_cranelift::{
    JitCodeObservation, JitCompiler, JitCurrentNativeUnavailable, JitNativePublicationKind,
    JitNativeReturnStatus, NativeDiagnosticBatch, static_artifact_key,
};
use dreamvm_loader::parse_beam;
use dreamvm_native_code::{
    Fingerprint, NativeDiagnosticProduct, NativeExitKind, NativeFunctionIdentity,
    NativeFunctionRole, NativeGuardDisposition, NativeGuardKind, NativeHelper, RuntimeIdentity,
};
use dreamvm_term::AtomIndex;
#[cfg(feature = "unsafe-jit")]
use dreamvm_term::Term;

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn fixture_module(name: &str, _atoms: &AtomTable, bifs: &BifTable) -> DreamModule {
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).expect("parse fixture BEAM");
    lower(&repr, bifs).expect("lower fixture BEAM")
}

fn observation_key(module: &DreamModule) -> dreamvm_native_code::PersistentArtifactKey {
    static_artifact_key(
        module.metadata.source_identity,
        RuntimeIdentity {
            otp_release: "28".to_owned(),
            runtime_profile: "current-native-observation".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: Fingerprint::new([0x91; 32]),
            bif_abi: Fingerprint::new([0x92; 32]),
        },
    )
    .expect("real fixture admits a persistent comparison key")
}

fn test_module(
    name: &str,
) -> (
    Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let (image, [module, function]) = support::portable_atom_image([name, "run"]);
    let mut offsets = LabelOffsets::new();
    offsets.insert(Label(1), 0);
    offsets.insert(Label(2), 2);
    let owner = support::activate(DreamModule::with_defaults(
        image,
        module,
        vec![FunctionIr {
            name: function,
            arity: 0,
            entry: Label(2),
        }],
        vec![
            Instruction::Label { n: 1 },
            Instruction::FuncInfo {
                module,
                function,
                arity: 0,
            },
            Instruction::Label { n: 2 },
            Instruction::Return,
        ],
        offsets,
    ));
    let function = support::activated_atom(&owner, function);
    (owner, function)
}

#[test]
fn observer_counts_exact_emitted_text_and_compiler_lifetime() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let observation = JitCodeObservation::install().expect("observation slot");
    let (module, function) = test_module("observed_compile");
    let compiler = {
        let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("JIT compiler");
        compiler
            .compile_function(&module, function, 0)
            .expect("simple return compiles");
        let snapshot = observation.snapshot();
        assert_eq!(snapshot.direct_compilers_created, 1);
        assert_eq!(snapshot.direct_compile_jobs_started, 1);
        assert_eq!(snapshot.compile_jobs_succeeded, 1);
        assert!(snapshot.emitted_definitions > 0);
        assert!(snapshot.emitted_text_bytes > 0);
        assert_eq!(
            snapshot.emitted_definitions,
            snapshot.compiler_retained_definitions
        );
        assert_eq!(
            snapshot.emitted_text_bytes,
            snapshot.compiler_retained_text_bytes
        );
        assert_eq!(snapshot.sources.len(), 1);
        assert_eq!(snapshot.sources[0].jobs_succeeded, 1);
        compiler
    };
    drop(compiler);
    let snapshot = observation.snapshot();
    assert_eq!(snapshot.live_compilers, 0);
    assert_eq!(snapshot.compiler_retained_definitions, 0);
    assert_eq!(
        snapshot.compiler_reclaimed_definitions,
        snapshot.emitted_definitions
    );
    assert_eq!(
        snapshot.compiler_reclaimed_text_bytes,
        snapshot.emitted_text_bytes
    );
}

#[test]
fn stopped_reset_preserves_live_compiler_and_binding_gauges() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let observation = JitCodeObservation::install().expect("observation slot");
    let (module, function) = test_module("observed_reset");
    let mut compiler = JitCompiler::new(Arc::new(BifTable::new())).expect("JIT compiler");
    let compiled = compiler
        .compile_function(&module, function, 0)
        .expect("simple return compiles");

    observation.reset();
    let snapshot = observation.snapshot();
    assert_eq!(snapshot.direct_compilers_created, 0);
    assert_eq!(snapshot.binding_groups_created, 0);
    assert_eq!(snapshot.emitted_definitions, 0);
    assert_eq!(snapshot.live_compilers, 1);
    assert!(snapshot.compiler_retained_definitions > 0);
    assert!(snapshot.compiler_retained_text_bytes > 0);
    assert!(snapshot.live_binding_groups > 0);
    assert!(snapshot.live_binding_contexts > 0);

    drop(compiled);
    drop(compiler);
    let snapshot = observation.snapshot();
    assert_eq!(snapshot.live_binding_groups, 0);
    assert_eq!(snapshot.live_compilers, 0);
    assert!(snapshot.binding_groups_reclaimed > 0);
    assert_eq!(snapshot.compilers_dropped, 1);
}

#[test]
fn real_bitmatch_packet_conserves_semantic_and_emitted_work_with_code_lifetime() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let observation = JitCodeObservation::install().expect("observation slot");
    let atoms = AtomTable::default();
    let bifs = Arc::new(BifTable::new());
    let module = fixture_module("jit_bitmatch", &atoms, &bifs);
    let function = module
        .functions
        .iter()
        .find(|function| {
            module
                .atom(function.name)
                .is_some_and(|name| name.as_str() == "sum32")
                && function.arity == 2
        })
        .expect("jit_bitmatch:sum32/2 fixture entry")
        .clone();
    let facts = module
        .analyze_function(&function)
        .expect("semantic facts for jit_bitmatch:sum32/2");
    let execution = facts.compiler_execution_ir();
    let key = observation_key(&module);
    let selected = NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry);
    let mut diagnostics = NativeDiagnosticBatch::new(selected, &key);
    let owner = support::activate(module);
    let function_name = support::activated_atom(&owner, function.name);
    let mut compiler = JitCompiler::new(Arc::clone(&bifs)).expect("JIT compiler");
    let compiled = compiler
        .compile_function_with_diagnostics(&owner, function_name, function.arity, &mut diagnostics)
        .expect("observed sum32/2 compilation");
    let packet = diagnostics
        .current_native_observation_packet(&owner, &execution)
        .expect("validated current-native packet");
    let lifetime = observation.snapshot();

    assert_eq!(
        packet.execution_instructions,
        execution.instructions().len() as u64
    );
    assert_eq!(
        packet.semantic_statepoints,
        execution.statepoints().cloned().collect::<Vec<_>>()
    );
    assert_eq!(packet.semantic_statepoints.len(), 5);
    assert!(matches!(
        &packet.semantic_statepoints[0],
        statepoint
            if statepoint.source.offset.index() == 4
                && statepoint.subsite == InstructionSubsite::Instruction
                && statepoint.reason == StatepointReason::GarbageCollection
                && statepoint.roots == StatepointRoots::LiveXPrefix(2)
    ));
    assert!(matches!(
        &packet.semantic_statepoints[1],
        statepoint
            if statepoint.source.offset.index() == 5
                && statepoint.subsite == InstructionSubsite::BsMatchCommand(1)
                && statepoint.reason == StatepointReason::GarbageCollection
                && statepoint.roots == StatepointRoots::LiveXPrefix(2)
    ));
    assert!(matches!(
        &packet.semantic_statepoints[4],
        statepoint
            if statepoint.source.offset.index() == 9
                && statepoint.reason == StatepointReason::Call
                && statepoint.roots == StatepointRoots::BackendDataflow
    ));
    let unresolved = [
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            instruction: InstructionOffset::new(5),
            command: 1,
            remaining: BsMatchRemainingProof::Ensured(32),
            gap: BsMatchProofGap::SitePrerequisite {
                gap: InternalSiteProofGap::MatchContextTypeUnavailable,
            },
        },
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            instruction: InstructionOffset::new(5),
            command: 1,
            remaining: BsMatchRemainingProof::Ensured(32),
            gap: BsMatchProofGap::SitePrerequisite {
                gap: InternalSiteProofGap::WholeFrameYInitializationUnavailable,
            },
        },
        UnresolvedOutcomeProof::UnprovenBsMatchCommand {
            instruction: InstructionOffset::new(5),
            command: 1,
            remaining: BsMatchRemainingProof::Ensured(32),
            gap: BsMatchProofGap::LivePrefixInitializationUnproven { live: 2 },
        },
    ];
    assert_eq!(execution.unresolved_outcomes(), &unresolved);
    assert_eq!(packet.unresolved_outcomes, unresolved.len() as u64);
    assert_eq!(packet.definitions.len(), 1);
    let definition = &packet.definitions[0];
    assert_eq!(definition.definition, selected);
    assert_eq!(definition.product, NativeDiagnosticProduct::LiveJit);
    assert_eq!(
        definition.clif_instructions,
        definition.source_attributed_instructions + definition.unattributed_instructions
    );
    assert_eq!(
        definition.indirect_calls,
        definition.helper_calls.len() as u64 + definition.other_indirect_calls
    );
    assert!(definition.helper_calls.iter().any(|call| {
        matches!(
            call.helper,
            NativeHelper::BsStartMatch | NativeHelper::BsMatch
        ) && call.source.is_some()
    }));
    assert_eq!(
        definition
            .helper_calls
            .iter()
            .map(|call| call.helper)
            .collect::<Vec<_>>(),
        vec![
            NativeHelper::BsStartMatch,
            NativeHelper::BsMatch,
            NativeHelper::StoreInt,
            NativeHelper::StoreInt,
            NativeHelper::MoveXX,
        ]
    );
    assert!(
        definition
            .semantic_guards
            .iter()
            .all(|guard| guard.disposition == NativeGuardDisposition::Emitted)
    );
    assert_eq!(
        definition
            .semantic_guards
            .iter()
            .map(|guard| guard.kind)
            .collect::<Vec<_>>(),
        vec![
            NativeGuardKind::Type,
            NativeGuardKind::Bounds,
            NativeGuardKind::Shape,
            NativeGuardKind::SmallInteger,
            NativeGuardKind::SmallInteger,
        ]
    );
    assert_eq!(
        definition
            .semantic_exits
            .iter()
            .map(|exit| exit.kind)
            .collect::<Vec<_>>(),
        vec![
            NativeExitKind::Deopt,
            NativeExitKind::Deopt,
            NativeExitKind::Deopt,
            NativeExitKind::Yield,
            NativeExitKind::Return,
        ]
    );
    assert!(definition.reduction_instructions > 0);
    assert_eq!(definition.interrupt_checks, 0);
    assert_eq!(definition.full_register_publications, 0);
    assert!(definition.partial_publications.is_empty());
    assert_eq!(
        definition
            .returns
            .iter()
            .map(|site| site.status)
            .collect::<Vec<_>>(),
        vec![
            JitNativeReturnStatus::Ok,
            JitNativeReturnStatus::Deopt,
            JitNativeReturnStatus::Yield,
        ]
    );
    assert_eq!(definition.clif_stack_slots, 0);
    assert_eq!(definition.machine_stack_slots, 0);
    assert!(packet.layouts.frame.size() > packet.layouts.code_context.size());
    assert_eq!(packet.layouts.register_home_word.size(), 8);
    assert_eq!(packet.layouts.fixed_x_home_words, 1_024);
    assert_eq!(packet.layouts.fixed_x_home_bytes, 8_192);
    assert_eq!(packet.layouts.scratch_y_home_words, 256);
    assert_eq!(packet.layouts.scratch_y_home_bytes, 2_048);
    assert_eq!(packet.layouts.scratch_continuation_words, 8_192);
    assert_eq!(packet.layouts.scratch_continuation_bytes, 65_536);
    assert!(
        packet
            .unavailable
            .contains(&JitCurrentNativeUnavailable::BackendPhysicalSpillBytes)
    );
    assert!(
        packet
            .unavailable
            .contains(&JitCurrentNativeUnavailable::DynamicHelperInvocations)
    );

    assert_eq!(lifetime.direct_compile_jobs_started, 1);
    assert_eq!(lifetime.compile_jobs_succeeded, 1);
    assert_eq!(
        lifetime.direct_compile_jobs_started,
        lifetime.compile_jobs_succeeded
            + lifetime.compile_jobs_unsupported
            + lifetime.compile_jobs_missing_function
            + lifetime.compile_jobs_binding_failure
            + lifetime.compile_jobs_backend_failure
            + lifetime.compile_jobs_diagnostic_failure
    );
    assert!(lifetime.emitted_definitions >= packet.definitions.len() as u64);
    assert!(lifetime.emitted_text_bytes >= definition.machine_bytes);
    #[cfg(feature = "unsafe-jit")]
    assert!(lifetime.live_native_entry_bindings > 0);
    #[cfg(not(feature = "unsafe-jit"))]
    assert_eq!(lifetime.live_native_entry_bindings, 0);

    drop(compiled);
    drop(compiler);
    let reclaimed = observation.snapshot();
    assert_eq!(reclaimed.live_native_entry_bindings, 0);
    assert_eq!(reclaimed.compiler_retained_text_bytes, 0);
}

#[test]
fn real_lattice_packet_reports_exact_home_synchronization_sites() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let atoms = AtomTable::default();
    let bifs = Arc::new(BifTable::new());
    let module = fixture_module("lattice_loop", &atoms, &bifs);
    let function = module
        .functions
        .iter()
        .find(|function| {
            module
                .atom(function.name)
                .is_some_and(|name| name.as_str() == "run")
                && function.arity == 2
        })
        .expect("lattice_loop:run/2 fixture entry")
        .clone();
    let execution = module
        .analyze_function(&function)
        .expect("semantic facts for lattice_loop:run/2")
        .compiler_execution_ir();
    let selected = NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry);
    let mut diagnostics = NativeDiagnosticBatch::new(selected, &observation_key(&module));
    let owner = support::activate(module);
    let function_name = support::activated_atom(&owner, function.name);
    let mut compiler = JitCompiler::new(Arc::clone(&bifs)).expect("JIT compiler");
    let _compiled = compiler
        .compile_function_with_diagnostics(&owner, function_name, function.arity, &mut diagnostics)
        .expect("observed lattice_loop:run/2 compilation");
    let packet = diagnostics
        .current_native_observation_packet(&owner, &execution)
        .expect("validated current-native packet");
    let definition = &packet.definitions[0];

    assert_eq!(definition.definition, selected);
    assert_eq!(definition.product, NativeDiagnosticProduct::LiveJit);
    assert_eq!(
        definition
            .semantic_guards
            .iter()
            .map(|guard| (guard.kind, guard.disposition))
            .collect::<Vec<_>>(),
        vec![
            (NativeGuardKind::Overflow, NativeGuardDisposition::Emitted),
            (NativeGuardKind::Overflow, NativeGuardDisposition::Emitted),
            (NativeGuardKind::Overflow, NativeGuardDisposition::Emitted),
        ]
    );
    assert_eq!(
        definition
            .semantic_exits
            .iter()
            .map(|exit| exit.kind)
            .collect::<Vec<_>>(),
        vec![
            NativeExitKind::Deopt,
            NativeExitKind::Deopt,
            NativeExitKind::Deopt,
            NativeExitKind::Yield,
            NativeExitKind::Return,
        ]
    );
    assert_eq!(definition.partial_publications.len(), 2);
    assert!(definition.partial_publications.iter().all(|publication| {
        publication.kind == JitNativePublicationKind::LatticeXHomeSynchronization
            && publication.x_words == Some(1)
            && publication.y_words == Some(0)
            && publication.frame_fields.is_empty()
    }));
    assert_eq!(
        definition
            .helper_calls
            .iter()
            .filter(|call| call.helper == NativeHelper::StoreInt)
            .count(),
        4
    );
    assert_eq!(definition.full_register_publications, 0);
}

#[cfg(feature = "unsafe-jit")]
#[test]
fn scheduler_hooks_report_duplicate_source_work_and_live_cache_ownership() {
    let _serial = TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner());
    let observation = JitCodeObservation::install().expect("observation slot");
    let (module, function) = test_module("observed_scheduler_hook");
    let bif_table = Arc::new(BifTable::new());
    let epoch = Arc::new(dreamvm_interp::CodeLoadEpoch::new());
    let hooks = [
        leaf_jit_factory()
            .expect("the Cranelift leaf JIT must be available in its own backend test"),
        leaf_jit_factory()
            .expect("the Cranelift leaf JIT must be available in its own backend test"),
    ];
    let mut x_regs = vec![Term::nil(); 1024];

    for hook in &hooks {
        for call in 0..8 {
            let mut fcalls = 4_000;
            let outcome = hook.try_call(
                module.as_ref(),
                &function,
                0,
                &mut x_regs,
                &bif_table,
                &mut fcalls,
                false,
                Some(&module),
                &epoch,
                None,
            );
            if call < 7 {
                assert!(matches!(
                    outcome,
                    dreamvm_interp::LeafJitOutcome::NotCompiled
                ));
            } else {
                assert!(matches!(
                    outcome,
                    dreamvm_interp::LeafJitOutcome::Ran(Ok(_))
                ));
            }
        }
    }

    let snapshot = observation.snapshot();
    assert_eq!(snapshot.scheduler_compilers_created, 2);
    assert_eq!(snapshot.cold_call_bypasses, 14);
    assert_eq!(snapshot.scheduler_compile_jobs_started, 2);
    assert_eq!(snapshot.compile_jobs_succeeded, 2);
    assert_eq!(snapshot.dynamic_cache_roots, 2);
    assert_eq!(snapshot.retired_cache_roots, 0);
    assert_eq!(snapshot.live_native_entry_bindings, 2);
    assert!(snapshot.live_binding_groups >= 2);
    assert_eq!(snapshot.scheduler_source_pairs, 2);
    assert_eq!(snapshot.cross_scheduler_duplicate_sources, 1);
    assert_eq!(snapshot.cross_scheduler_redundant_source_pairs, 1);

    drop(hooks);
    let snapshot = observation.snapshot();
    assert_eq!(snapshot.live_compilers, 0);
    assert_eq!(snapshot.live_native_entry_bindings, 0);
    assert_eq!(snapshot.live_binding_groups, 0);
    assert_eq!(snapshot.compiler_retained_text_bytes, 0);
}
