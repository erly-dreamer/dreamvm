//! A VM that owns the process's OS signals traps them for Rust and delivers
//! handled ones to `erl_signal_server`, as the `erl` emulator does.

#![cfg(all(unix, feature = "beam-std"))]

use std::sync::mpsc;
use std::time::Duration;

use dreamvm_host_runtime::{
    BootError, Delivery, OsSignal, ProcessSpec, ShutdownOutcome, TrapSignalError, Vm, VmConfig,
    atom,
};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::Atom;

const TIMEOUT: Duration = Duration::from_secs(5);

fn raise(signal: &str) {
    let status = std::process::Command::new("kill")
        .args([&format!("-{signal}"), &std::process::id().to_string()])
        .status()
        .expect("kill runs");
    assert!(status.success());
}

#[test]
fn an_owning_vm_traps_and_delivers_os_signals() {
    // A VM that does not own the signals cannot trap them.
    let plain = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    assert!(matches!(
        plain.node().trap_signal(OsSignal::Usr1, |_| {}),
        Err(TrapSignalError::NotOwner)
    ));

    let vm = Vm::start_blocking(VmConfig::new().os_signals(true)).expect("owning VM boots");
    // Only one VM in a process owns the signals.
    let second = Vm::start_blocking(VmConfig::new().os_signals(true));
    assert!(
        matches!(second, Err(BootError::OsSignals(_))),
        "{:?}",
        second.err()
    );

    // A Rust trap observes SIGUSR1 instead of its default action.
    let (tx, rx) = mpsc::channel();
    let trap = vm
        .node()
        .trap_signal(OsSignal::Usr1, move |signal| {
            let _ = tx.send(signal);
        })
        .expect("SIGUSR1 traps");
    raise("USR1");
    assert_eq!(rx.recv_timeout(TIMEOUT), Ok(OsSignal::Usr1));
    assert!(matches!(
        vm.node().trap_signal(OsSignal::Stop, |_| {}),
        Err(TrapSignalError::Uncatchable(OsSignal::Stop))
    ));
    drop(trap);

    // os:set_signal(sigusr2, handle) sends {notify, sigusr2} to erl_signal_server.
    let (notify_tx, notify_rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(
            ProcessSpec::thread(move |mut ctx| {
                ctx.ready();
                while let Some(delivery) = ctx.recv::<(Atom, Atom)>() {
                    if let Delivery::Info(notify) = delivery {
                        let _ = notify_tx.send(notify);
                    }
                }
                Ok(())
            })
            .registered(atom("erl_signal_server")),
        )
        .expect("signal server stand-in starts");
    let ok: Atom = vm
        .node()
        .eval_blocking::<OwnedTerm, Atom>(
            "os",
            "set_signal",
            &[
                OwnedTerm::from_atom(atom("sigusr2")),
                OwnedTerm::from_atom(atom("handle")),
            ],
            TIMEOUT,
        )
        .expect("os:set_signal answers");
    assert_eq!(ok, atom("ok"));
    raise("USR2");
    assert_eq!(
        notify_rx.recv_timeout(TIMEOUT),
        Ok((atom("notify"), atom("sigusr2")))
    );

    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
    // Stopping the owner releases the claim for the next VM.
    let next = Vm::start_blocking(VmConfig::new().os_signals(true)).expect("claim is free again");
    assert_eq!(next.stop_blocking(), ShutdownOutcome::Drained);
    assert_eq!(plain.stop_blocking(), ShutdownOutcome::Drained);
}

/// Runs in its own process under nextest, so it owns the signals alone.
#[test]
fn a_process_traps_a_signal_into_its_mailbox() {
    let vm = Vm::start_blocking(VmConfig::new().os_signals(true)).expect("owning VM boots");
    let (tx, rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let handle = vm
        .node()
        .spawn_process_blocking(ProcessSpec::thread(move |mut ctx| {
            ctx.trap_signal(OsSignal::Winch).expect("SIGWINCH traps");
            ctx.trap_signal(OsSignal::Winch)
                .expect("trapping again changes nothing");
            ctx.ready();
            let _ = ready_tx.send(());
            if let Some(Delivery::Signal(signal)) = ctx.recv::<OwnedTerm>() {
                let _ = tx.send(signal);
            }
            Ok(())
        }))
        .expect("process starts");
    ready_rx.recv_timeout(TIMEOUT).expect("trap installed");
    raise("WINCH");
    assert_eq!(rx.recv_timeout(TIMEOUT), Ok(OsSignal::Winch));
    while handle.is_alive() {
        std::thread::sleep(Duration::from_millis(1));
    }
    drop(handle);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// Runs in its own process under nextest, so it owns the signals alone.
#[test]
#[cfg(feature = "fiber")]
fn a_fiber_traps_a_signal_into_its_mailbox() {
    let vm = Vm::start_blocking(VmConfig::new().os_signals(true)).expect("owning VM boots");
    let (tx, rx) = mpsc::channel();
    let (ready_tx, ready_rx) = mpsc::channel();
    let handle = vm
        .node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            fiber.trap_signal(OsSignal::Winch).expect("SIGWINCH traps");
            fiber
                .trap_signal(OsSignal::Winch)
                .expect("trapping again changes nothing");
            let _ = ready_tx.send(());
            if let Ok(Delivery::Signal(signal)) = fiber.recv_timeout::<OwnedTerm>(TIMEOUT) {
                let _ = tx.send(signal);
            }
            Ok(())
        }))
        .expect("fiber starts");
    ready_rx.recv_timeout(TIMEOUT).expect("trap installed");
    raise("WINCH");
    assert_eq!(rx.recv_timeout(TIMEOUT), Ok(OsSignal::Winch));
    while handle.is_alive() {
        std::thread::sleep(Duration::from_millis(1));
    }
    drop(handle);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
#[cfg(feature = "fiber")]
fn a_fiber_on_a_vm_without_signals_cannot_trap() {
    let vm = Vm::start_blocking(VmConfig::new()).expect("VM boots");
    let (tx, rx) = mpsc::channel();
    vm.node()
        .spawn_process_blocking(ProcessSpec::fiber(move |fiber| {
            let _ = tx.send(matches!(
                fiber.trap_signal(OsSignal::Winch),
                Err(TrapSignalError::NotOwner)
            ));
            Ok(())
        }))
        .expect("fiber starts");
    assert_eq!(rx.recv_timeout(TIMEOUT), Ok(true));
    let _ = vm.stop_blocking();
}
