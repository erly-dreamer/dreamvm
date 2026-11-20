//! The seams a distribution layer attaches to: node identity and subsystem hooks.

#![cfg(feature = "beam")]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_host_runtime::{ProcessSpec, ShutdownOutcome, Vm, VmConfig};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(10);

fn erlang<R: for<'a> dreamvm_nif::core_codec::BeamDecode<'a>>(vm: &Vm, function: &str) -> R {
    vm.node()
        .eval_blocking("erlang", function, &[] as &[OwnedTerm], TIMEOUT)
        .unwrap_or_else(|e| panic!("erlang:{function}/0 answers: {e}"))
}

#[test]
fn a_named_vm_reports_its_name_and_adopted_creation_to_beam_and_rust() {
    let vm = Vm::start_blocking(VmConfig::new().named_node("seams@127.0.0.1")).expect("VM boots");
    assert_eq!(erlang::<Atom>(&vm, "node"), Atom::known("seams@127.0.0.1"));

    vm.core().adopt_creation(0x1234_5678);
    let creation: i64 = vm
        .node()
        .eval_blocking(
            "erlang",
            "system_info",
            &[OwnedTerm::from_atom(Atom::known("creation"))],
            TIMEOUT,
        )
        .expect("system_info(creation)");
    assert_eq!(creation, 0x1234_5678);
    let reference = vm.node().make_ref().expect("VM is running");
    assert_eq!(reference.creation(), 0x1234_5678);

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn an_unnamed_vm_keeps_otps_nonode_identity() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    assert_eq!(erlang::<Atom>(&vm, "node"), Atom::known("nonode@nohost"));
    let creation: i64 = vm
        .node()
        .eval_blocking(
            "erlang",
            "system_info",
            &[OwnedTerm::from_atom(Atom::known("creation"))],
            TIMEOUT,
        )
        .expect("system_info(creation)");
    assert_eq!(creation, 0);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Counts the process exits the VM reports to an upper layer.
#[derive(Default)]
struct ExitCounter(AtomicUsize);

impl dreamvm_core_actor::CoreSubsystemHooks for ExitCounter {
    fn on_actor_exit(
        &self,
        _dead_pid: dreamvm_core_word::RawWord,
        _reason_atom: u32,
        _reason: &dreamvm_core_actor::DetachedTerm,
    ) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

fn run_one_process(vm: &Vm) {
    let handle = vm
        .node()
        .spawn_process_blocking(ProcessSpec::async_task(|_ctx| async { Ok(()) }))
        .expect("spawn");
    handle
        .wait_timeout_blocking(TIMEOUT)
        .expect("process exits");
}

#[test]
fn installed_subsystem_hooks_see_process_exits_and_install_once() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let hooks = Arc::new(ExitCounter::default());
    vm.core()
        .install_external_subsystem_hooks(
            Arc::clone(&hooks) as Arc<dyn dreamvm_core_actor::CoreSubsystemHooks>
        )
        .unwrap_or_else(|_| panic!("first install succeeds"));
    run_one_process(&vm);
    // The exit reaches the hooks as the process retires, which can follow the
    // waiter's wake-up.
    let deadline = std::time::Instant::now() + TIMEOUT;
    while hooks.0.load(Ordering::SeqCst) == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(1));
    }
    assert!(
        hooks.0.load(Ordering::SeqCst) >= 1,
        "the installed hooks observe the exit"
    );

    let second = Arc::new(ExitCounter::default());
    assert!(
        vm.core().install_external_subsystem_hooks(second).is_err(),
        "hooks install once per VM"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
