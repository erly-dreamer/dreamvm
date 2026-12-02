//! A linked Rust supervisor answers `supervisor` calls the way OTP's
//! `supervisor.erl` does while a child is still starting or restarting:
//! deferred calls, exits, and restart retries run in arrival order, and
//! `count_children/1` counts only live children as active.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dreamvm_host_runtime::{
    Child, ProcessExit, ProcessSpec, ShutdownOutcome, SupervisorSpec, Vm, VmConfig, atom,
};
use dreamvm_nif::core_codec::OwnedTerm;
use erly_symbols::{Atom, Pid};

const TIMEOUT: Duration = Duration::from_secs(10);

const PROBE: &str = r"
-module(linked_sup_probe).
-export([holder/0, exit_then_call/2, call_then_kill/3, outcome/1]).

%% A stand-in parent: on request it sends the supervisor a `shutdown` exit
%% signal and then a call, so both arrive in that order.
holder() ->
    Holder = spawn(fun() ->
        process_flag(trap_exit, true),
        receive {exit_then_call, From, Sup, Request} ->
            Mon = monitor(process, Sup),
            exit(whereis(Sup), shutdown),
            Sup ! {'$gen_call', {self(), Mon}, Request},
            From ! {self(), sent},
            await(Mon)
        end
    end),
    register(sup_holder, Holder),
    Holder.

exit_then_call(Sup, Request) ->
    sup_holder ! {exit_then_call, self(), Sup, Request},
    receive {_, sent} -> ok end.

%% Calls the supervisor, then kills `Victim` and waits for it to die, so the
%% call is queued before the victim's exit and the victim is dead before the
%% supervisor can answer.
call_then_kill(Sup, Request, Victim) ->
    Self = self(),
    Caller = spawn(fun() ->
        Mon = monitor(process, Sup),
        Sup ! {'$gen_call', {self(), Mon}, Request},
        VictimPid = whereis(Victim),
        VictimMon = monitor(process, VictimPid),
        exit(VictimPid, kill),
        receive {'DOWN', VictimMon, process, VictimPid, _} -> ok end,
        Self ! {self(), sent},
        await(Mon)
    end),
    register(sup_caller, Caller),
    receive {Caller, sent} -> ok end.

await(Mon) ->
    Outcome =
        receive
            {Mon, Reply} -> demonitor(Mon, [flush]), {reply, Reply};
            {'DOWN', Mon, process, _, Reason} -> {down, Reason}
        end,
    receive {From, outcome} -> From ! {self(), Outcome} end.

%% The outcome of the call made by the process registered as `Name`.
outcome(Name) ->
    Caller = whereis(Name),
    Caller ! {self(), outcome},
    receive {Caller, Outcome} -> Outcome after 5000 -> timeout end.
";

fn boot() -> Vm {
    let otp = dreamvm_test::toolchain::OtpInstallation::discover().expect("pinned OTP");
    let vm =
        Vm::start_blocking(VmConfig::new().library_dir(otp.root().join("lib"))).expect("VM boots");
    vm.node()
        .compile_and_load_blocking(PROBE, TIMEOUT)
        .expect("probe loads");
    vm
}

/// A worker registered under its id that reports each start, then runs until
/// it is killed.
fn reporting_worker(id: &str, starts: Sender<()>) -> Child {
    let name = atom(id);
    Child::process(name.clone(), move || {
        let starts = starts.clone();
        ProcessSpec::thread(move |mut ctx| {
            ctx.ready();
            let _ = starts.send(());
            while ctx.recv::<OwnedTerm>().is_some() {}
            Ok(())
        })
        .registered(name.clone())
    })
}

/// A worker whose first start announces itself and waits for `gate` before
/// reporting ready, holding its supervisor in child startup.
fn gated_worker(id: &str, started: Sender<()>, gate: Receiver<()>) -> Child {
    let gate = Arc::new(Mutex::new(Some(gate)));
    Child::process(atom(id), move || {
        let started = started.clone();
        let gate = Arc::clone(&gate);
        ProcessSpec::thread(move |mut ctx| {
            if let Some(gate) = gate.lock().expect("gate").take() {
                let _ = started.send(());
                let _ = gate.recv();
            }
            ctx.ready();
            while ctx.recv::<OwnedTerm>().is_some() {}
            Ok(())
        })
    })
}

#[test]
fn a_parent_exit_queued_before_a_call_stops_the_supervisor_first() {
    let vm = boot();
    let node = vm.node().clone();
    let holder: Pid = node
        .eval_blocking("linked_sup_probe", "holder", &[] as &[Atom], TIMEOUT)
        .expect("holder spawns");

    let (started_tx, started_rx) = channel();
    let (gate_tx, gate_rx) = channel();
    let spawner = {
        let node = node.clone();
        let holder = holder.clone();
        std::thread::spawn(move || {
            node.spawn_supervisor_linked_blocking(
                SupervisorSpec::new()
                    .registered(atom("exit_first_sup"))
                    .child(gated_worker("gated", started_tx, gate_rx)),
                holder,
            )
        })
    };
    started_rx.recv_timeout(TIMEOUT).expect("child starts");

    let _: Atom = node
        .eval_blocking(
            "linked_sup_probe",
            "exit_then_call",
            &[atom("exit_first_sup"), atom("which_children")],
            TIMEOUT,
        )
        .expect("exit and call sent");
    gate_tx.send(()).expect("release child");

    let supervisor = spawner
        .join()
        .expect("spawner thread")
        .expect("supervisor starts");
    let _ = supervisor.wait_blocking();
    let (tag, _): (Atom, OwnedTerm) = node
        .eval_blocking(
            "linked_sup_probe",
            "outcome",
            &[atom("sup_holder")],
            TIMEOUT,
        )
        .expect("call outcome");
    assert_eq!(tag, atom("down"), "the call overtook the parent exit");
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

#[test]
fn count_children_counts_only_live_children_as_active() {
    let vm = boot();
    let node = vm.node().clone();

    let (victim_tx, victim_rx) = channel();
    let (started_tx, started_rx) = channel();
    let (gate_tx, gate_rx) = channel();
    let spawner = {
        let node = node.clone();
        std::thread::spawn(move || {
            node.spawn_supervisor_blocking(
                SupervisorSpec::new()
                    .registered(atom("liveness_sup"))
                    .child(reporting_worker("victim", victim_tx))
                    .child(gated_worker("gated", started_tx, gate_rx)),
            )
        })
    };
    victim_rx.recv_timeout(TIMEOUT).expect("victim starts");
    started_rx
        .recv_timeout(TIMEOUT)
        .expect("gated child starts");

    let _: Atom = node
        .eval_blocking(
            "linked_sup_probe",
            "call_then_kill",
            &[atom("liveness_sup"), atom("count_children"), atom("victim")],
            TIMEOUT,
        )
        .expect("call sent and victim killed");
    gate_tx.send(()).expect("release child");
    let supervisor = spawner
        .join()
        .expect("spawner thread")
        .expect("supervisor starts");

    let (tag, counts): (Atom, Vec<(Atom, i64)>) = node
        .eval_blocking(
            "linked_sup_probe",
            "outcome",
            &[atom("sup_caller")],
            TIMEOUT,
        )
        .expect("call outcome");
    assert_eq!(tag, atom("reply"));
    assert_eq!(
        counts,
        [
            (atom("specs"), 2),
            (atom("active"), 1),
            (atom("supervisors"), 0),
            (atom("workers"), 2),
        ]
    );
    drop(supervisor);
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}

/// A worker whose first start crashes soon after it is ready and whose later
/// starts each fail after `start_delay`, reporting every failed start.
fn flaky_worker(id: &str, start_delay: Duration, failures: Sender<()>) -> Child {
    let starts = std::sync::atomic::AtomicUsize::new(0);
    Child::process(atom(id), move || {
        let first = starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0;
        let failures = failures.clone();
        ProcessSpec::thread(move |mut ctx| {
            if first {
                ctx.ready();
                std::thread::sleep(Duration::from_millis(20));
                return Err(ProcessExit::stop("boom"));
            }
            std::thread::sleep(start_delay);
            let _ = failures.send(());
            Err(ProcessExit::stop("start_failed"))
        })
    })
}

#[test]
fn a_parent_exit_during_failing_restarts_stops_the_supervisor() {
    let vm = boot();
    let node = vm.node().clone();
    let holder: Pid = node
        .eval_blocking("linked_sup_probe", "holder", &[] as &[Atom], TIMEOUT)
        .expect("holder spawns");

    // Each failed start outlasts the intensity period, so the restarts never
    // exhaust it.
    let (failures_tx, failures_rx) = channel();
    let supervisor = node
        .spawn_supervisor_linked_blocking(
            SupervisorSpec::new()
                .registered(atom("retrying_sup"))
                .intensity(1, Duration::from_millis(50))
                .child(flaky_worker(
                    "flaky",
                    Duration::from_millis(100),
                    failures_tx,
                )),
            holder,
        )
        .expect("supervisor starts");
    for _ in 0..2 {
        failures_rx.recv_timeout(TIMEOUT).expect("restart fails");
    }

    let _: Atom = node
        .eval_blocking(
            "linked_sup_probe",
            "exit_then_call",
            &[atom("retrying_sup"), atom("which_children")],
            TIMEOUT,
        )
        .expect("exit and call sent");
    let deadline = std::time::Instant::now() + TIMEOUT;
    while supervisor.is_alive() {
        assert!(
            std::time::Instant::now() < deadline,
            "the restart retries kept the parent exit waiting"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    let (tag, _): (Atom, OwnedTerm) = node
        .eval_blocking(
            "linked_sup_probe",
            "outcome",
            &[atom("sup_holder")],
            TIMEOUT,
        )
        .expect("call outcome");
    assert_eq!(tag, atom("down"));
    assert_eq!(vm.stop_blocking(), ShutdownOutcome::Drained);
}
