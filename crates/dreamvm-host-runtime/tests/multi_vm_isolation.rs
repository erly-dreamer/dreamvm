//! Two VMs in one OS process keep their own registered names, named ETS
//! tables, persistent terms, call-trace patterns, and unique-integer
//! guarantees. Each case does the same thing in both VMs and checks that
//! neither VM observes the other's state.

#![cfg(feature = "beam")]

use std::collections::HashSet;
use std::time::Duration;

use dreamvm_host_runtime::{
    Delivery, ProcessHandle, ProcessSpec, ShutdownOutcome, Vm, VmConfig, atom,
};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);
const PROBE: &str = "per_vm_state_probe";

fn boot() -> Vm {
    Vm::start_blocking(
        VmConfig::new().with_beam_bytes(dreamvm_test_fixtures::fixture_bytes(PROBE).to_vec()),
    )
    .expect("VM boots with the probe fixture")
}

fn atom_term(name: &str) -> OwnedTerm {
    OwnedTerm::encode(&atom(name)).expect("encode atom")
}

fn eval<R: for<'a> dreamvm_nif::core_codec::BeamDecode<'a>>(
    vm: &Vm,
    module: &str,
    function: &str,
    args: &[OwnedTerm],
) -> R {
    vm.node()
        .eval_blocking(module, function, args, TIMEOUT)
        .unwrap_or_else(|error| panic!("{module}:{function}: {error:?}"))
}

/// A Rust process registered as `name` that returns when told `stop`.
fn registered(vm: &Vm, name: &str) -> ProcessHandle {
    vm.node()
        .spawn_process_blocking(
            ProcessSpec::async_task(|mut ctx| async move {
                ctx.ready();
                while let Some(delivery) = ctx.recv::<OwnedTerm>().await {
                    if matches!(delivery, Delivery::Info(ref t) if t.as_atom() == Some(atom("stop")))
                    {
                        break;
                    }
                }
                Ok(())
            })
            .registered(atom(name)),
        )
        .unwrap_or_else(|error| panic!("register {name}: {error:?}"))
}

#[test]
fn registered_names_belong_to_one_vm() {
    let (first, second) = (boot(), boot());

    // The same name registers in both VMs.
    let in_first = registered(&first, "per_vm_name");
    let _in_second = registered(&second, "per_vm_name");
    let _only_first = registered(&first, "only_in_first");

    let unregistered: Atom = eval(&second, "erlang", "whereis", &[atom_term("only_in_first")]);
    assert_eq!(unregistered, atom("undefined"));
    assert!(second.node().whereis("only_in_first").is_none());

    // Ending the first VM's process frees only the first VM's name.
    in_first.send_blocking(atom("stop")).expect("stop");
    in_first
        .wait_timeout_blocking(TIMEOUT)
        .expect("the first VM's process exits");
    assert!(first.node().whereis("per_vm_name").is_none());
    assert!(second.node().whereis("per_vm_name").is_some());
    let registered: Vec<Atom> = eval(&second, "erlang", "registered", &[]);
    assert!(registered.contains(&atom("per_vm_name")));

    assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn named_ets_tables_belong_to_one_vm() {
    let (first, second) = (boot(), boot());

    // `ets:new/2` raises `badarg` for a name already in use, so the second
    // create succeeds only if the first VM's table is invisible to it.
    let owners: Vec<OwnedTerm> = [(&first, "first"), (&second, "second")]
        .into_iter()
        .map(|(vm, value)| {
            eval(
                vm,
                PROBE,
                "own_table",
                &[atom_term("per_vm_table"), atom_term(value)],
            )
        })
        .collect();
    for (vm, value) in [(&first, "first"), (&second, "second")] {
        let seen: Atom = eval(vm, PROBE, "table_value", &[atom_term("per_vm_table")]);
        assert_eq!(seen, atom(value));
    }

    // The owners are plain BEAM processes; stop them so each VM drains.
    for (vm, owner) in [&first, &second].into_iter().zip(owners) {
        let _: Atom = eval(vm, "erlang", "send", &[owner, atom_term("stop")]);
    }

    assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn persistent_terms_belong_to_one_vm() {
    let (first, second) = (boot(), boot());

    for (vm, value) in [(&first, "first"), (&second, "second")] {
        let ok: Atom = eval(
            vm,
            "persistent_term",
            "put",
            &[atom_term("per_vm_key"), atom_term(value)],
        );
        assert_eq!(ok, atom("ok"));
    }
    let ok: Atom = eval(
        &first,
        "persistent_term",
        "put",
        &[atom_term("only_in_first"), atom_term("present")],
    );
    assert_eq!(ok, atom("ok"));

    for (vm, value) in [(&first, "first"), (&second, "second")] {
        let seen: Atom = eval(vm, "persistent_term", "get", &[atom_term("per_vm_key")]);
        assert_eq!(seen, atom(value));
    }
    let missing: Atom = eval(
        &second,
        "persistent_term",
        "get",
        &[atom_term("only_in_first"), atom_term("missing")],
    );
    assert_eq!(missing, atom("missing"));

    assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn call_trace_patterns_belong_to_one_vm() {
    let (first, second) = (boot(), boot());

    let traced: i64 = eval(&first, PROBE, "traced_calls", &[atom_term("true")]);
    assert_eq!(traced, 1, "the pattern traces the call in its own VM");

    // The second VM traces the same process flags but has no pattern of its
    // own, so its call is not traced.
    let state: (Atom, Atom) = eval(&second, PROBE, "pattern_state", &[]);
    assert_eq!(state, (atom("traced"), atom("false")));
    let traced: i64 = eval(&second, PROBE, "traced_calls", &[atom_term("false")]);
    assert_eq!(traced, 0, "another VM's pattern does not trace this VM");

    // The first VM's pattern is still in place.
    let state: (Atom, Atom) = eval(&first, PROBE, "pattern_state", &[]);
    assert_eq!(state, (atom("traced"), atom("local")));
    let traced: i64 = eval(&first, PROBE, "traced_calls", &[atom_term("false")]);
    assert_eq!(traced, 1);

    assert_eq!(first.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(second.stop_blocking(), ShutdownOutcome::Drained);
}

/// OTP promises `erlang:unique_integer/0,1` values unique, and the
/// `monotonic` ones strictly increasing, within one runtime system instance.
/// It promises nothing about values across instances, so neither does this
/// test.
#[test]
fn unique_integers_keep_their_guarantees_within_each_vm() {
    const ROUNDS: usize = 20;
    const BATCH: i64 = 200;
    let vms = [boot(), boot()];

    std::thread::scope(|scope| {
        for vm in &vms {
            scope.spawn(move || {
                let mut plain = HashSet::new();
                let mut last_monotonic = i64::MIN;
                for _ in 0..ROUNDS {
                    let (unique, monotonic): (Vec<i64>, Vec<i64>) =
                        eval(vm, PROBE, "unique_integers", &[OwnedTerm::from_i64(BATCH)]);
                    for value in unique {
                        assert!(plain.insert(value), "unique_integer() repeated {value}");
                    }
                    for value in monotonic {
                        assert!(
                            value > last_monotonic,
                            "unique_integer([monotonic]) went from {last_monotonic} to {value}"
                        );
                        last_monotonic = value;
                    }
                }
            });
        }
    });

    for vm in vms {
        assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    }
}
