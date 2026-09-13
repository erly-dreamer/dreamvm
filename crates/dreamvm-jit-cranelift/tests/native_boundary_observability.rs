//! Exact JIT-boundary attribution over a direct checked BIF lowering.

#![cfg(all(feature = "unsafe-jit", feature = "test-observability"))]

mod support;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_ir::{DreamModule, Instruction, ModuleAtomIndex, lower};
use dreamvm_jit_cranelift::{
    JitCompiler, JitCurrentNativeUnavailable, JitNativeFrameField, JitNativePublicationKind,
    JitNativeReturnStatus, NativeDiagnosticBatch, static_artifact_key,
};
use dreamvm_loader::parse_beam;
use dreamvm_native_code::{
    Fingerprint, NativeBoundaryProbe, NativeBoundarySelector, NativeBoundarySnapshot,
    NativeDiagnosticProduct, NativeExitKind, NativeFunctionIdentity, NativeFunctionRole,
    NativeGuardDisposition, NativeGuardKind, NativeHelper, NativeSourceLocation, RuntimeIdentity,
    SharedNativeDefinitionIdentity,
};
use dreamvm_term::{AtomIndex, Term};

const ITERATIONS: i64 = 64;

fn load_fixture(_atoms: &AtomTable, bifs: &BifTable) -> DreamModule {
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("subsys_counters"))
        .expect("parse subsys_counters.beam");
    lower(&repr, bifs).expect("lower subsys_counters.beam")
}

fn observation_key(module: &DreamModule) -> dreamvm_native_code::PersistentArtifactKey {
    static_artifact_key(
        module.metadata.source_identity,
        RuntimeIdentity {
            otp_release: "28".to_owned(),
            runtime_profile: "current-native-runtime-join".to_owned(),
            runtime_archives: BTreeMap::new(),
            features: BTreeSet::new(),
            capabilities: BTreeSet::new(),
            helper_abi: Fingerprint::new([0xa1; 32]),
            bif_abi: Fingerprint::new([0xa2; 32]),
        },
    )
    .expect("real fixture admits a persistent comparison key")
}

fn selected_site(module: &DreamModule) -> (ModuleAtomIndex, SharedNativeDefinitionIdentity, u64) {
    let function = module
        .functions
        .iter()
        .find(|function| {
            module
                .atom(function.name)
                .is_some_and(|name| name.as_str() == "add_loop")
                && function.arity == 2
        })
        .expect("fixture contains add_loop/2");
    let mut sites = module
        .instructions
        .iter()
        .enumerate()
        .filter(|(ip, instruction)| {
            module.function_at_ip(*ip) == Some(function)
                && matches!(
                    instruction,
                    Instruction::CallExt { dest, .. }
                        if module.atom(dest.module).is_some_and(|name| name.as_str() == "counters")
                            && module.atom(dest.function).is_some_and(|name| name.as_str() == "add")
                            && dest.arity == 3
                )
        })
        .map(|(ip, _)| u64::try_from(ip).expect("instruction offset fits u64"));
    let callsite = sites.next().expect("add_loop/2 calls counters:add/3");
    assert!(
        sites.next().is_none(),
        "selected external callsite is unique"
    );
    let definition = SharedNativeDefinitionIdentity::new(
        module.metadata.source_identity,
        NativeFunctionIdentity::new(function.entry.0, NativeFunctionRole::Entry),
    );
    (function.name, definition, callsite)
}

fn dispatch_return(bifs: &BifTable, module: &str, function: &str, args: &[Term]) -> Term {
    let bif = bifs
        .lookup(module, function, args.len() as u32)
        .unwrap_or_else(|| panic!("missing {module}:{function}/{}", args.len()));
    match bifs.dispatch(bif, args) {
        NativeOutcome::Return(result) => result,
        other => panic!("{module}:{function}/{} returned {other:?}", args.len()),
    }
}

fn run_add_loop(
    module: Arc<dreamvm_code_server::ActivatedExecutionModule>,
    function: AtomIndex,
    bifs: Arc<BifTable>,
) {
    std::thread::spawn(move || {
        let counter = dispatch_return(&bifs, "counters", "new", &[Term::int(1), Term::nil()]);
        let result = dreamvm_interp::call_function_shared_with_epoch_and_bif_table(
            module,
            function,
            &[counter.clone(), Term::int(ITERATIONS)],
            &bifs,
            Arc::new(dreamvm_interp::CodeLoadEpoch::new()),
        )
        .expect("subsys_counters:add_loop/2 completes");
        assert!(
            matches!(result.view(), dreamvm_term::ReprView::Atom(atom) if atom.atom().as_str() == "ok")
        );
        let total = dispatch_return(&bifs, "counters", "get", &[counter, Term::int(1)]);
        assert_eq!(total.as_int(), Some(ITERATIONS));
    })
    .join()
    .expect("fresh JIT worker completes");
}

fn assert_direct_route(snapshot: NativeBoundarySnapshot) {
    let interpreted = 8;
    assert_eq!(snapshot.static_entry_attempts, 0);
    assert_eq!(snapshot.dynamic_entry_attempts, 1);
    assert_eq!(snapshot.native_completions, 1);
    assert_eq!(snapshot.native_deoptimizations, 0);
    assert_eq!(snapshot.native_resumes, 0);
    assert_eq!(snapshot.native_callsite_hits, 0);
    assert_eq!(snapshot.interpreter_callsite_hits, interpreted);
    assert_eq!(snapshot.bif_dispatches, interpreted);
    assert_eq!(snapshot.argument_materializations, interpreted);
    assert_eq!(snapshot.reduction_cost_evaluations, interpreted);
    assert_eq!(snapshot.reduction_precharges, interpreted);
    assert_eq!(snapshot.extra_reduction_drains, interpreted);
    assert_eq!(snapshot.tuple_validations, interpreted);
    assert_eq!(snapshot.backend_validations, interpreted);
    assert_eq!(snapshot.reference_term_validations, interpreted);
    assert_eq!(snapshot.counters_payload_downcasts, interpreted);
    assert_eq!(snapshot.magic_ref_identity_validations, interpreted);
    assert_eq!(snapshot.index_validations, interpreted);
    assert_eq!(snapshot.increment_validations, interpreted);
    assert_eq!(snapshot.atomic_updates, interpreted);
    assert_eq!(snapshot.bif_ok_results, interpreted);
    assert_eq!(snapshot.interpreter_result_installs, interpreted);
}

fn definition_only_snapshot(route: NativeBoundarySnapshot) -> NativeBoundarySnapshot {
    NativeBoundarySnapshot {
        static_entry_attempts: route.static_entry_attempts,
        dynamic_entry_attempts: route.dynamic_entry_attempts,
        native_completions: route.native_completions,
        native_deoptimizations: route.native_deoptimizations,
        native_resumes: route.native_resumes,
        ..NativeBoundarySnapshot::default()
    }
}

#[test]
fn exact_counters_site_distinguishes_direct_native_completion_from_warmup() {
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    let atoms = AtomTable::default();
    let bifs = Arc::new(BifTable::new());
    let module = load_fixture(&atoms, &bifs);
    let (function_locus, definition, callsite) = selected_site(&module);
    let function_ir = module
        .functions
        .iter()
        .find(|candidate| candidate.name == function_locus && candidate.arity == 2)
        .expect("selected add_loop/2 function remains present");
    let execution = module
        .analyze_function(function_ir)
        .expect("semantic facts for subsys_counters:add_loop/2")
        .compiler_execution_ir();
    let mut diagnostics =
        NativeDiagnosticBatch::new(definition.function(), &observation_key(&module));
    let module = support::activate(module);
    let function = support::activated_atom(&module, function_locus);
    let static_packet = {
        let mut compiler = JitCompiler::new(Arc::clone(&bifs)).expect("diagnostic JIT compiler");
        let _compiled = compiler
            .compile_function_with_diagnostics(&module, function.clone(), 2, &mut diagnostics)
            .expect("observed subsys_counters:add_loop/2 compilation");
        diagnostics
            .current_native_observation_packet(&module, &execution)
            .expect("validated static packet for runtime-selected definition")
    };
    assert_eq!(static_packet.identity.source(), definition.source());
    let [static_definition] = static_packet.definitions.as_slice() else {
        panic!("selected runtime definition must have one static packet entry");
    };
    assert_eq!(static_definition.definition, definition.function());
    assert_eq!(static_definition.product, NativeDiagnosticProduct::LiveJit);
    assert_eq!(static_packet.semantic_statepoints.len(), 4);
    assert_eq!(static_definition.helper_calls.len(), 12);
    assert_eq!(
        static_definition
            .helper_calls
            .iter()
            .filter(|helper| {
                helper.helper == NativeHelper::CountersAddCallExt
                    && helper.source
                        == Some(NativeSourceLocation::BeamInstruction { offset: callsite })
            })
            .count(),
        1
    );
    assert_eq!(
        static_definition
            .returns
            .iter()
            .map(|site| site.status)
            .collect::<Vec<_>>(),
        vec![
            JitNativeReturnStatus::Ok,
            JitNativeReturnStatus::Unwind,
            JitNativeReturnStatus::Deopt,
            JitNativeReturnStatus::Yield,
        ]
    );
    assert_eq!(static_definition.semantic_guards.len(), 1);
    assert_eq!(
        (
            static_definition.semantic_guards[0].kind,
            static_definition.semantic_guards[0].disposition,
        ),
        (
            NativeGuardKind::SmallInteger,
            NativeGuardDisposition::Emitted,
        )
    );
    assert_eq!(
        static_definition
            .semantic_exits
            .iter()
            .map(|exit| exit.kind)
            .collect::<Vec<_>>(),
        vec![
            NativeExitKind::Return,
            NativeExitKind::Deopt,
            NativeExitKind::Yield,
        ]
    );
    assert_eq!(static_definition.full_register_publications, 0);
    assert_eq!(static_definition.partial_publications.len(), 1);
    let publication = &static_definition.partial_publications[0];
    assert_eq!(
        publication.kind,
        JitNativePublicationKind::UnwindMaterialization
    );
    assert_eq!(
        (publication.x_words, publication.y_words),
        (Some(0), Some(0))
    );
    assert_eq!(
        publication.frame_fields,
        vec![
            JitNativeFrameField::YLen,
            JitNativeFrameField::StackWords,
            JitNativeFrameField::UnwindBuffer,
        ]
    );
    assert!(
        static_packet
            .unavailable
            .contains(&JitCurrentNativeUnavailable::DynamicHelperInvocations)
    );

    let exact_route = {
        let probe = NativeBoundaryProbe::install(NativeBoundarySelector::new(
            definition,
            NativeSourceLocation::BeamInstruction { offset: callsite },
            "counters",
            "add",
            3,
        ))
        .expect("exact-site probe installs");
        run_add_loop(Arc::clone(&module), function.clone(), Arc::clone(&bifs));
        let snapshot = probe.snapshot();
        assert_direct_route(snapshot);
        snapshot
    };

    {
        // Use a fresh runtime module so the next selector has independent
        // warmup state with identical durable definition and source identities.
        let mismatch_module = load_fixture(&atoms, &bifs);
        let (mismatch_function, mismatch_definition, mismatch_callsite) =
            selected_site(&mismatch_module);
        let mismatch_module = support::activate(mismatch_module);
        let mismatch_function = support::activated_atom(&mismatch_module, mismatch_function);
        assert_eq!(mismatch_definition, definition);
        assert_eq!(mismatch_callsite, callsite);
        let probe = NativeBoundaryProbe::install(NativeBoundarySelector::new(
            definition,
            NativeSourceLocation::BeamInstruction { offset: callsite },
            "counters",
            "sub",
            3,
        ))
        .expect("target-mismatch probe installs after the first owner drops");
        run_add_loop(mismatch_module, mismatch_function, Arc::clone(&bifs));
        assert_eq!(
            probe.snapshot(),
            definition_only_snapshot(exact_route),
            "a target mismatch retains definition events but masks site and body events"
        );
    }

    {
        let mismatch_module = load_fixture(&atoms, &bifs);
        let (mismatch_function, reloaded_definition, mismatch_callsite) =
            selected_site(&mismatch_module);
        let mismatch_module = support::activate(mismatch_module);
        let mismatch_function = support::activated_atom(&mismatch_module, mismatch_function);
        assert_eq!(reloaded_definition, definition);
        assert_eq!(mismatch_callsite, callsite);
        let mismatched_definition = SharedNativeDefinitionIdentity::new(
            definition.source(),
            NativeFunctionIdentity::new(
                definition.function().entry_label(),
                NativeFunctionRole::FusedEntry,
            ),
        );
        let probe = NativeBoundaryProbe::install(NativeBoundarySelector::new(
            mismatched_definition,
            NativeSourceLocation::BeamInstruction { offset: callsite },
            "counters",
            "add",
            3,
        ))
        .expect("definition-mismatch probe installs after the second owner drops");
        run_add_loop(mismatch_module, mismatch_function, bifs);
        assert_eq!(probe.snapshot(), NativeBoundarySnapshot::default());
    }
}
