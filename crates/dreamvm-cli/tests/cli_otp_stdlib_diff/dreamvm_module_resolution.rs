//! The `dreamvm` module is one namespace: `spawn_native/2,3` is Erlang code in
//! the support module the command-line VM loads, and the VM supplies the other
//! functions through stubs in the same module, as OTP's `erlang` module does.
//!
//! The export table must name every function the VM supplies, and a call must
//! reach the VM's implementation rather than the stub's `nif_error(undefined)`.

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
        .expect("support module loads");
    vm
}

/// `dreamvm:module_info(exports)` as sorted `(name, arity)` pairs.
fn exports(vm: &mut VmIsolate) -> Vec<(String, u8)> {
    let list = value(
        vm.run_scheduled_etf("dreamvm", "module_info", &[atom("exports")])
            .expect("module_info runs"),
    );
    let Term::List { elements, .. } = &list else {
        panic!("module_info(exports) is a list: {list:?}");
    };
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
    let erlang_defined = [("spawn_native", 2), ("spawn_native", 3)];
    let generated = [("module_info", 0), ("module_info", 1)];
    let stubs: Vec<(String, u8)> = exports(&mut vm)
        .into_iter()
        .filter(|(name, arity)| {
            !erlang_defined
                .iter()
                .chain(&generated)
                .any(|(n, a)| n == name && a == arity)
        })
        .collect();
    let mut registered: Vec<(String, u8)> = CoreBifRegistry::public_exports_for_module("dreamvm")
        .into_iter()
        .map(|(name, arity)| (name.to_owned(), arity))
        .collect();
    registered.sort();
    assert_eq!(
        registered, stubs,
        "each VM-supplied dreamvm function needs a stub in sources/dreamvm.erl"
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

    // Without an attached native child host the module still answers.
    let spawned = value(
        vm.run_scheduled_etf(
            "dreamvm",
            "spawn_native",
            &[atom("no_such_native_type"), Term::Nil, atom("no_such_name")],
        )
        .expect("spawn_native runs"),
    );
    assert_eq!(spawned, Term::Tuple(vec![atom("error"), atom("notsup")]));
}
