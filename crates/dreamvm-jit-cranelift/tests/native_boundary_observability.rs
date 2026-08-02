//! Exact JIT-boundary attribution over a real dispatch-trampoline replay.

#![cfg(all(feature = "unsafe-jit", feature = "test-observability"))]

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_error::NativeOutcome;
use dreamvm_ir::{AtomLowerer, DreamModule, Instruction, lower};
use dreamvm_loader::parse_beam;
use dreamvm_native_code::{
    NativeBoundaryProbe, NativeBoundarySelector, NativeBoundarySnapshot, NativeFunctionIdentity,
    NativeFunctionRole, NativeSourceLocation, SharedNativeDefinitionIdentity,
};
use dreamvm_term::{AtomIndex, Term};

const ITERATIONS: i64 = 64;

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> AtomIndex {
        self.0.intern(atom.as_str()).expect("intern must succeed")
    }
}

fn load_fixture(atoms: &AtomTable, bifs: &BifTable) -> DreamModule {
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("subsys_counters"))
        .expect("parse subsys_counters.beam");
    lower(&repr, &TableLowerer(atoms), bifs).expect("lower subsys_counters.beam")
}

fn selected_site(module: &DreamModule) -> (AtomIndex, SharedNativeDefinitionIdentity, u64) {
    let function = module
        .functions
        .iter()
        .find(|function| function.name.atom().as_str() == "add_loop" && function.arity == 2)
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
                        if dest.module.atom().as_str() == "counters"
                            && dest.function.atom().as_str() == "add"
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
    (function.name.clone(), definition, callsite)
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

fn run_add_loop(module: Arc<DreamModule>, function: AtomIndex, bifs: Arc<BifTable>) {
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

fn assert_exact_route(snapshot: NativeBoundarySnapshot) {
    let count = ITERATIONS as u64;
    assert_eq!(snapshot.static_entry_attempts, 0);
    assert!(snapshot.dynamic_entry_attempts > 0);
    assert!(snapshot.dynamic_entry_attempts < count);
    assert_eq!(snapshot.native_completions, 0);
    assert_eq!(
        snapshot.native_deoptimizations,
        snapshot.dynamic_entry_attempts
    );
    assert_eq!(snapshot.native_resumes, 0);
    assert_eq!(
        snapshot.native_callsite_hits,
        snapshot.native_deoptimizations
    );
    assert_eq!(snapshot.interpreter_callsite_hits, count);
    assert_eq!(snapshot.bif_dispatches, count);
    assert_eq!(snapshot.argument_materializations, count);
    assert_eq!(snapshot.reduction_cost_evaluations, count);
    assert_eq!(snapshot.reduction_precharges, count);
    assert_eq!(snapshot.extra_reduction_drains, count);
    assert_eq!(snapshot.tuple_validations, count);
    assert_eq!(snapshot.backend_validations, count);
    assert_eq!(snapshot.resource_term_validations, count);
    assert_eq!(snapshot.resource_type_validations, count);
    assert_eq!(snapshot.resource_downcasts, count);
    assert_eq!(snapshot.index_validations, count);
    assert_eq!(snapshot.increment_validations, count);
    assert_eq!(snapshot.atomic_updates, count);
    assert_eq!(snapshot.bif_ok_results, count);
    assert_eq!(snapshot.interpreter_result_installs, count);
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
fn exact_counters_site_distinguishes_native_deopt_and_interpreter_replay() {
    dreamvm_interp::register_leaf_jit_factory(dreamvm_jit_cranelift::leaf_jit_factory);

    let atoms = AtomTable::default();
    let bifs = Arc::new(BifTable::new());
    let module = Arc::new(load_fixture(&atoms, &bifs));
    let (function, definition, callsite) = selected_site(&module);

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
        assert_exact_route(snapshot);
        snapshot
    };

    {
        // The interpreter marks a demoted local callsite in the module's
        // runtime-only skip bitmap. Reload the same committed BEAM bytes so the
        // next selector sees a fresh runtime generation with identical durable
        // definition and source identities.
        let mismatch_module = Arc::new(load_fixture(&atoms, &bifs));
        let (mismatch_function, mismatch_definition, mismatch_callsite) =
            selected_site(&mismatch_module);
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
        let mismatch_module = Arc::new(load_fixture(&atoms, &bifs));
        let (mismatch_function, reloaded_definition, mismatch_callsite) =
            selected_site(&mismatch_module);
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
