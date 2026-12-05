//! The seams a distribution layer attaches to: node identity and subsystem hooks.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use dreamvm_host_runtime::internal_seams::vm_core;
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
    let vm = Vm::start_blocking(VmConfig::new().node_name("seams@127.0.0.1")).expect("VM boots");
    assert_eq!(erlang::<Atom>(&vm, "node"), Atom::known("seams@127.0.0.1"));

    vm_core(&vm).adopt_creation(0x1234_5678);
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
        _seq_token: Option<&dreamvm_core_actor::DetachedSeqTraceToken>,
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
    vm_core(&vm)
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
        vm_core(&vm)
            .install_external_subsystem_hooks(second)
            .is_err(),
        "hooks install once per VM"
    );
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// The fiber's and thread's own pids after the VM adopts its EPMD creation,
/// and those pids after a round trip through an echo, carry the adopted
/// creation, including for a fiber that started before the change. The echo is
/// addressed by name: a `Pid` value taken before the change names the previous
/// incarnation.
#[test]
#[cfg(feature = "fiber")]
fn fiber_and_thread_homes_read_the_adopted_creation_live() {
    use dreamvm_host_runtime::{Delivery, atom};
    use erly_symbols::Pid;
    use std::sync::mpsc;

    let vm = Vm::start_blocking(VmConfig::new().node_name("live@127.0.0.1")).expect("VM boots");
    let node = vm.node();
    let _echo = node
        .spawn_process_blocking(
            ProcessSpec::thread(|mut ctx| {
                ctx.ready();
                while let Some(delivery) = ctx.recv::<(Pid, Pid)>() {
                    if let Delivery::Info((reply_to, pid)) = delivery {
                        let _ = ctx.send(reply_to, pid);
                    }
                }
                Ok(())
            })
            .named("echo"),
        )
        .expect("echo");
    let (tx, rx) = mpsc::channel();

    let fiber_tx = tx.clone();
    let fiber = node
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let _ = fiber.recv::<OwnedTerm>();
            let me = fiber.self_pid();
            fiber.send("echo", (me.clone(), me.clone())).expect("send");
            let echoed = match fiber.recv::<Pid>() {
                Delivery::Info(pid) => Some(pid),
                _ => None,
            };
            let _ = fiber_tx.send(("fiber", me, echoed));
            Ok(())
        }))
        .expect("fiber");

    vm_core(&vm).adopt_creation(0x0bad_cafe);
    fiber.send_blocking(atom("go")).expect("wake the fiber");
    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        ctx.ready();
        let me = ctx.self_pid();
        ctx.send("echo", (me.clone(), me.clone())).expect("send");
        let echoed = match ctx.recv::<Pid>() {
            Some(Delivery::Info(pid)) => Some(pid),
            _ => None,
        };
        let _ = tx.send(("thread", me, echoed));
        Ok(())
    }))
    .expect("thread");

    for _ in 0..2 {
        let (home, me, echoed) = rx.recv_timeout(TIMEOUT).expect("home reports");
        assert_eq!(me.creation(), 0x0bad_cafe, "{home} self_pid");
        assert_eq!(echoed.as_ref(), Some(&me), "{home} pid round trip");
    }
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A handle kept from before the node registers with EPMD names its process
/// with the adopted creation, so the pid it returns still reaches it.
#[test]
fn a_handle_kept_across_adopt_creation_returns_a_live_pid() {
    use dreamvm_host_runtime::{Delivery, atom};
    use std::sync::mpsc;

    let vm = Vm::start_blocking(VmConfig::new().node_name("kept@127.0.0.1")).expect("VM boots");
    let node = vm.node();
    let (tx, rx) = mpsc::channel();
    let kept = node
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            if let Some(Delivery::Info(msg)) = ctx.recv::<OwnedTerm>() {
                let _ = tx.send(msg.as_atom());
            }
            Ok(())
        }))
        .expect("process starts");
    vm_core(&vm).adopt_creation(0x0dd_ba11);
    let pid = kept.pid();
    assert_eq!(pid.creation(), 0x0dd_ba11);
    node.spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
        ctx.send(pid, atom("found")).expect("the pid resolves");
        ctx.ready();
        Ok(())
    }))
    .expect("sender starts");
    assert_eq!(rx.recv_timeout(TIMEOUT), Ok(Some(atom("found"))));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
