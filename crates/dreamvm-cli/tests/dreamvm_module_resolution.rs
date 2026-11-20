//! The command-line VM loads the `dreamvm` support module for
//! `dreamvm:spawn_native/2,3`; BIF-registered `dreamvm:*` functions must still
//! resolve next to it.

use dreamvm::{CoreExecOutcome, CoreVm};
use dreamvm_core_bif::registry::{CoreBifEnv, CoreBifRegistration};
use dreamvm_core_bif::{BifRet, BifVal};
use dreamvm_core_word::RawWord;
use erly_etf::Term;
use erly_symbols::Atom;

fn probe<'call>(env: &mut CoreBifEnv<'_, 'call, '_>, _args: &[BifVal<'call>]) -> BifRet<'call> {
    let probed = env.ctx.brand_raw(RawWord::atom(env.atoms.intern("probed")));
    BifRet::ok(probed)
}

inventory::submit! {
    CoreBifRegistration {
        module: "dreamvm",
        function: "module_resolution_probe",
        arity: 0,
        base_cost: 1,
        capability: None,
        is_public: true,
        wants_process: false,
        func: probe,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: concat!(module_path!(), "::probe"),
    }
}

fn atom(name: &str) -> Term {
    Term::Atom(Atom::known(name))
}

fn value(outcome: CoreExecOutcome) -> Term {
    match outcome {
        CoreExecOutcome::Value(term) => term,
        other => panic!("expected a value, got {other:?}"),
    }
}

#[test]
fn dreamvm_bifs_resolve_next_to_the_support_module() {
    let mut vm = CoreVm::new();
    vm.load_bytes(dreamvm_host_runtime::DREAMVM_MODULE_BEAM, "dreamvm.beam")
        .expect("support module loads");
    let probed = vm
        .run_scheduled_etf("dreamvm", "module_resolution_probe", &[])
        .expect("probe runs");
    assert_eq!(value(probed), atom("probed"));

    // Without an attached native child host the module still answers.
    let spawned = vm
        .run_scheduled_etf(
            "dreamvm",
            "spawn_native",
            &[atom("no_such_native_type"), Term::Nil, atom("no_such_name")],
        )
        .expect("spawn_native runs");
    assert_eq!(
        value(spawned),
        Term::Tuple(vec![atom("error"), atom("notsup")])
    );
}
