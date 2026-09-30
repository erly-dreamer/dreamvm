//! Exact interpreter-side native-boundary attribution over real BEAM code.

#![cfg(feature = "test-observability")]

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, Instruction, lower};
use dreamvm_loader::parse_beam;
use dreamvm_native_code::{
    NativeBoundaryProbe, NativeBoundarySelector, NativeBoundarySnapshot, NativeFunctionIdentity,
    NativeFunctionRole, NativeSourceLocation, SharedNativeDefinitionIdentity,
};
use dreamvm_test_harness::Harness;
use erly_etf::Term;

#[path = "support/portable_terms.rs"]
mod portable_terms;
use portable_terms::{integer, portable};

const ITERATIONS: i64 = 7;

fn load_fixture(_atoms: &AtomTable, bifs: &BifTable) -> DreamModule {
    let repr = parse_beam(dreamvm_test_fixtures::fixture_bytes("subsys_counters"))
        .expect("parse subsys_counters.beam");
    lower(&repr, bifs).expect("lower subsys_counters.beam")
}

fn selected_site(module: &DreamModule) -> (SharedNativeDefinitionIdentity, u64) {
    let function = module
        .functions
        .iter()
        .find(|function| {
            module.atom(function.name).expect("function atom").as_str() == "add_loop"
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
                        if module.atom(dest.module).expect("external module atom").as_str() == "counters"
                            && module.atom(dest.function).expect("external function atom").as_str() == "add"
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
    (definition, callsite)
}

fn run_add_loop(harness: &Harness) {
    let result = harness
        .call("subsys_counters", "run", &[integer(1), integer(ITERATIONS)])
        .result
        .map(portable)
        .expect("subsys_counters:run/2 completes");
    assert_eq!(
        result,
        Term::Tuple(vec![integer(1), integer(ITERATIONS), integer(ITERATIONS)])
    );
}

fn expected_interpreter_snapshot() -> NativeBoundarySnapshot {
    NativeBoundarySnapshot {
        interpreter_callsite_hits: ITERATIONS as u64,
        ..NativeBoundarySnapshot::default()
    }
}

#[test]
fn exact_counters_callsite_retains_the_interpreter_control_and_masks_mismatches() {
    let atoms = AtomTable::default();
    let bifs = BifTable::new();
    let module = load_fixture(&atoms, &bifs);
    let (definition, callsite) = selected_site(&module);
    let mut harness = Harness::new();
    harness
        .load_fixture("subsys_counters")
        .expect("counter fixture loads");

    {
        let probe = NativeBoundaryProbe::install(NativeBoundarySelector::new(
            definition,
            NativeSourceLocation::BeamInstruction { offset: callsite },
            "counters",
            "add",
            3,
        ))
        .expect("exact-site probe installs");
        run_add_loop(&harness);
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
        run_add_loop(&harness);
        assert_eq!(probe.snapshot(), NativeBoundarySnapshot::default());
    }
}
