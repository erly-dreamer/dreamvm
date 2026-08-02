//! Exact interpreter-side native-boundary attribution over real BEAM code.

#![cfg(feature = "test-observability")]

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

const ITERATIONS: i64 = 7;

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

fn dispatch_return(bifs: &BifTable, module: &str, function: &str, args: &[Term]) -> Term {
    let bif = bifs
        .lookup(module, function, args.len() as u32)
        .unwrap_or_else(|| panic!("missing {module}:{function}/{}", args.len()));
    match bifs.dispatch(bif, args) {
        NativeOutcome::Return(result) => result,
        other => panic!("{module}:{function}/{} returned {other:?}", args.len()),
    }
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

fn run_add_loop(module: &Arc<DreamModule>, function: &AtomIndex, bifs: &BifTable) -> Term {
    let counter = dispatch_return(bifs, "counters", "new", &[Term::int(1), Term::nil()]);
    let result = dreamvm_interp::call_function_shared(
        Arc::clone(module),
        function.clone(),
        &[counter.clone(), Term::int(ITERATIONS)],
        bifs,
    )
    .expect("subsys_counters:add_loop/2 completes");
    assert!(
        matches!(result.view(), dreamvm_term::ReprView::Atom(atom) if atom.atom().as_str() == "ok")
    );
    let total = dispatch_return(bifs, "counters", "get", &[counter, Term::int(1)]);
    assert_eq!(total.as_int(), Some(ITERATIONS));
    result
}

fn expected_interpreter_snapshot() -> NativeBoundarySnapshot {
    let count = ITERATIONS as u64;
    NativeBoundarySnapshot {
        static_entry_attempts: 0,
        dynamic_entry_attempts: 0,
        native_completions: 0,
        native_deoptimizations: 0,
        native_resumes: 0,
        native_callsite_hits: 0,
        interpreter_callsite_hits: count,
        bif_dispatches: count,
        argument_materializations: count,
        reduction_cost_evaluations: count,
        reduction_precharges: count,
        extra_reduction_drains: count,
        tuple_validations: count,
        backend_validations: count,
        resource_term_validations: count,
        resource_type_validations: count,
        resource_downcasts: count,
        index_validations: count,
        increment_validations: count,
        atomic_updates: count,
        bif_ok_results: count,
        interpreter_result_installs: count,
    }
}

#[test]
fn exact_counters_callsite_retains_the_interpreter_control_and_masks_mismatches() {
    let atoms = AtomTable::default();
    let bifs = BifTable::new();
    let module = Arc::new(load_fixture(&atoms, &bifs));
    let (function, definition, callsite) = selected_site(&module);

    {
        let probe = NativeBoundaryProbe::install(NativeBoundarySelector::new(
            definition,
            NativeSourceLocation::BeamInstruction { offset: callsite },
            "counters",
            "add",
            3,
        ))
        .expect("exact-site probe installs");
        run_add_loop(&module, &function, &bifs);
        assert_eq!(probe.snapshot(), expected_interpreter_snapshot());
    }

    {
        let probe = NativeBoundaryProbe::install(NativeBoundarySelector::new(
            definition,
            NativeSourceLocation::BeamInstruction { offset: callsite },
            "counters",
            "sub",
            3,
        ))
        .expect("mismatched probe installs after the first owner drops");
        run_add_loop(&module, &function, &bifs);
        assert_eq!(probe.snapshot(), NativeBoundarySnapshot::default());
    }
}
