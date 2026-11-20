//! An `OwnedTerm` returned from `.beam` evaluation decodes its atoms later.
#![cfg(feature = "beam")]

use std::time::Duration;

use dreamvm_host_runtime::{ShutdownOutcome, Vm, VmConfig, atom};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

#[test]
fn eval_result_owned_term_keeps_its_atoms() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    // `zeta_owned_term_probe` is new to the VM, so its id is far from the
    // bootstrap atoms an unbound decoder would have used.
    let pair: OwnedTerm = vm
        .node()
        .eval_blocking(
            "erlang",
            "list_to_tuple",
            &[vec![atom("zeta_owned_term_probe"), atom("ok")]],
            Duration::from_secs(5),
        )
        .expect("eval returns a tuple");
    let decoded: (Atom, Atom) = pair.decode().expect("the atoms decode");
    assert_eq!(decoded, (atom("zeta_owned_term_probe"), atom("ok")));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
