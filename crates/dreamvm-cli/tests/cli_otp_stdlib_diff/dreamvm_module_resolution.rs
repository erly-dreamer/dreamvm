//! The `dreamvm`, `dreamvm_native`, and `dreamvm_debug` support modules list
//! every VM-supplied BIF in their export tables (`module_info(exports)` and
//! `erlang:function_exported/3`), while `dreamvm_native:spawn_link/2,3` runs
//! Erlang supervision setup directly over `'__dreamvm_host':start_native_child/6`.

use dreamvm_core_bif::registry::CoreBifRegistry;
use dreamvm_host_runtime::core_vm::{ExecOutcome, VmIsolate};
use erly_etf::Term;
use erly_symbols::Atom;

fn atom(name: &str) -> Term {
    Term::Atom(Atom::known(name))
}

fn value(outcome: ExecOutcome) -> Term {
    match outcome {
        ExecOutcome::Value(term) => term,
        other => panic!("expected a value, got {other:?}"),
    }
}

fn loaded_vm() -> VmIsolate {
    let mut vm = VmIsolate::new();
    vm.load_bytes(dreamvm_host_runtime::DREAMVM_MODULE_BEAM, "dreamvm.beam")
        .expect("dreamvm support module loads");
    vm.load_bytes(
        dreamvm_host_runtime::DREAMVM_NATIVE_MODULE_BEAM,
        "dreamvm_native.beam",
    )
    .expect("dreamvm_native support module loads");
    vm.load_bytes(
        dreamvm_host_runtime::DREAMVM_DEBUG_MODULE_BEAM,
        "dreamvm_debug.beam",
    )
    .expect("dreamvm_debug support module loads");
    vm
}

/// `Mod:module_info(exports)` as sorted `(name, arity)` pairs.
fn exports(vm: &mut VmIsolate, module: &str) -> Vec<(String, u8)> {
    let list = value(
        vm.run_scheduled_etf(module, "module_info", &[atom("exports")])
            .expect("module_info runs"),
    );
    let Term::List { elements, tail } = &list else {
        panic!("module_info(exports) is a list: {list:?}");
    };
    assert!(
        matches!(tail.as_ref(), Term::Nil),
        "module_info(exports) must be a proper list: {list:?}"
    );
    let mut out: Vec<(String, u8)> = elements
        .iter()
        .map(|item| match item {
            Term::Tuple(pair) => match pair.as_slice() {
                [Term::Atom(name), Term::SmallInteger(arity)] => (name.as_str().to_owned(), *arity),
                other => panic!("unexpected export entry {other:?}"),
            },
            other => panic!("unexpected export entry {other:?}"),
        })
        .collect();
    out.sort();
    out
}

#[test]
fn every_registered_dreamvm_function_has_an_exported_stub() {
    let mut vm = loaded_vm();
    let generated = [("module_info", 0), ("module_info", 1)];
    let stubs: Vec<(String, u8)> = exports(&mut vm, "dreamvm")
        .into_iter()
        .filter(|(name, arity)| !generated.iter().any(|(n, a)| n == name && a == arity))
        .collect();
    let mut expected: Vec<(String, u8)> = CoreBifRegistry::public_exports_for_module("dreamvm")
        .into_iter()
        .map(|(name, arity)| (name.to_owned(), arity))
        .collect();
    // Kernel-dispatched diagnostic BIFs (`dream_debug.rs::try_eval_dreamvm_bif`):
    for (name, arity) in [
        ("context", 1_u8),
        ("context_info", 1_u8),
        ("incident_info", 1_u8),
    ] {
        if !expected.iter().any(|(n, a)| n == name && *a == arity) {
            expected.push((name.to_owned(), arity));
        }
    }
    expected.sort();
    assert_eq!(
        expected, stubs,
        "each VM-supplied dreamvm function needs a stub in sources/dreamvm.erl"
    );

    let debug_stubs: Vec<(String, u8)> = exports(&mut vm, "dreamvm_debug")
        .into_iter()
        .filter(|(name, arity)| !generated.iter().any(|(n, a)| n == name && a == arity))
        .collect();
    let mut expected_debug = vec![
        ("arm_break".to_owned(), 2),
        ("arm_context".to_owned(), 1),
        ("arm_context".to_owned(), 2),
        ("arm_lineage".to_owned(), 2),
        ("breakpoint".to_owned(), 3),
        ("breakpoints".to_owned(), 1),
        ("context_info".to_owned(), 1),
        ("freeze".to_owned(), 2),
        ("freeze".to_owned(), 3),
        ("guardrails".to_owned(), 0),
        ("incident_info".to_owned(), 1),
        ("lineage".to_owned(), 1),
        ("shadow_stack".to_owned(), 1),
        ("shadow_stack".to_owned(), 2),
        ("thaw".to_owned(), 1),
    ];
    expected_debug.sort();
    assert_eq!(
        expected_debug, debug_stubs,
        "each kernel dreamvm_debug BIF needs a stub in sources/dreamvm_debug.erl"
    );
}

#[test]
fn calls_reach_the_vm_implementation_and_the_erlang_code() {
    let mut vm = loaded_vm();
    let pool = value(
        vm.run_scheduled_etf("dreamvm", "blocking_pool_info", &[])
            .expect("blocking_pool_info runs"),
    );
    assert!(
        matches!(pool, Term::Map(_)),
        "the VM's blocking_pool_info/0 answers, not its stub: {pool:?}"
    );

    // Without an attached native child host, dreamvm_native:spawn_link/3 still answers.
    let spawned = value(
        vm.run_scheduled_etf(
            "dreamvm_native",
            "spawn_link",
            &[atom("no_such_native_type"), Term::Nil, atom("no_such_name")],
        )
        .expect("dreamvm_native:spawn_link runs"),
    );
    assert_eq!(spawned, Term::Tuple(vec![atom("error"), atom("notsup")]));
}
