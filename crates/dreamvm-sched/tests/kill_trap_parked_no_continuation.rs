#![cfg(feature = "beam")]

//! Fatal exits stop a selected trap before its continuation sends to a watcher.
//! A trappable exit still abandons the trap and resumes that continuation.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{
    BifArgs, BifCostMetadata, BifCostModel, BifRegistration, BifVisibility, NativeCall,
    NativeOutcome,
};
use dreamvm_process::{ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Pid};
use erly_symbols::Atom;

fn never_resolving_bif<'call>(
    _: &mut NativeCall<'call>,
    _: BifArgs<'call>,
) -> NativeOutcome<'call> {
    NativeOutcome::TrapFuture(Box::pin(std::future::pending()))
}

fn bif_table_with_park() -> BifTable {
    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    table.extend_entries([BifRegistration {
        module: "test_park",
        function: "park",
        arity: 0,
        func: never_resolving_bif,
        cost_model: BifCostModel::Constant(0),
        cost_metadata: BifCostMetadata::legacy(),
        capability: None,
        visibility: BifVisibility::Public,
        native_impl: env!("CARGO_PKG_NAME"),
        origin: module_path!(),
    }]);
    table
}

fn named_fixture_entry(
    scheduler: &mut Scheduler,
    fixture: &str,
    function: &str,
) -> (
    std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let name = scheduler
        .atom_table()
        .intern(fixture)
        .expect("fixture atom");
    if let Some(owner) = scheduler.acquire_current_dispatch_module(&name) {
        return (
            owner,
            scheduler.atom_table().intern(function).expect("entry atom"),
        );
    }
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
        .expect("parse signal fixture");
    let module = dreamvm_ir::lower(&repr, scheduler.arc_environment().bifs.bif_table.as_ref())
        .expect("lower signal fixture");
    let owner = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate signal fixture");
    let function = scheduler.atom_table().intern(function).expect("entry atom");
    (owner, function)
}
fn fixture_entry(
    scheduler: &mut Scheduler,
    function: &str,
) -> (
    std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    named_fixture_entry(scheduler, "signal_drain_sites", function)
}

fn victim_module(
    scheduler: &mut Scheduler,
) -> (
    std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    fixture_entry(scheduler, "trap_victim")
}
fn watcher_module(
    scheduler: &mut Scheduler,
) -> (
    std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    named_fixture_entry(scheduler, "waiting_suspend", "watched")
}
fn park_a_victim(trap_exit: bool) -> (Scheduler, Pid, Pid) {
    let mut sched = Scheduler::new(AtomTable::default(), bif_table_with_park())
        .expect("qualified test VM clock");

    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
            .expect("parse pinned signal wrapper");
        let module = dreamvm_ir::lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower pinned signal wrapper");
        sched
            .activate_portable_module(std::sync::Arc::new(module))
            .expect("activate pinned signal wrapper");
    }

    let watcher = quiet_peer(&mut sched);

    let (v_mod, v_fun) = victim_module(&mut sched);
    let plan = dreamvm_term::PreparedTermBuildPlan::build(0, |builder, _| {
        let value = builder.pid(watcher.clone())?;
        builder.select_result(value)
    })
    .expect("prepare watcher identity");
    let atoms = sched.arc_atom_table();
    let (argument, incident) = sched
        .test_with_resident_ops(|ops| {
            ops.with_term_domain_lease(|lease| {
                dreamvm_gc::ProcessHeap::build_off_vm_owned_plan(lease, plan, |atom: Atom| {
                    atoms.intern(atom.as_str())
                })
            })
        })
        .expect("build watcher argument in caller VM");
    assert!(!incident);
    let victim = sched.spawn_activated_module(
        v_mod,
        EntryPoint {
            function: v_fun,
            args: vec![argument],
        },
        SpawnOpts::default(),
    );
    if trap_exit {
        sched.test_with_resident_mut_preserving_membership(&victim, |process| {
            process.flags.trap_exit = true;
        });
    }

    let mut parked = false;
    for _ in 0..200 {
        let _ = sched.run_one();
        if sched
            .test_with_resident(&victim, |process| {
                process.status == ProcessStatus::TrapWaiting
            })
            .unwrap_or(false)
        {
            parked = true;
            break;
        }
    }
    assert!(parked, "the victim must park on the trapping BIF");
    (sched, victim, watcher)
}

/// A real parked selective receiver leaves DOWN and EXIT messages observable.
fn quiet_peer(sched: &mut Scheduler) -> Pid {
    let (module, function) = watcher_module(sched);
    let peer = sched.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..200 {
        if sched
            .test_with_resident(&peer, |process| process.status == ProcessStatus::Waiting)
            .unwrap_or(false)
        {
            return peer;
        }
        match sched.run_one() {
            RunResult::Exception(pid, error) if pid == peer => panic!("watcher raised: {error:?}"),
            RunResult::Exited(pid, reason, _) if pid == peer => {
                panic!("watcher exited before observation: {reason:?}")
            }
            RunResult::Drained => sched.park_for_io_public(1),
            _ => {}
        }
    }
    panic!("real watcher did not reach its selective receive within the drive bound");
}

fn queue_fatal_exit(sched: &Scheduler, from: &Pid, target: &Pid, reason: &str) {
    sched
        .host_op_sender()
        .send_selected_exit_source(
            from.clone(),
            target.clone(),
            dreamvm_node_substrate::SelectedHostSendSource::from_typed(
                Atom::from_utf8(reason.as_bytes()).expect("exit atom"),
            ),
            None,
        )
        .unwrap_or_else(|_| panic!("the live caller admits its selected exit source"));
}

fn drive_and_watch(sched: &mut Scheduler, watcher: &dreamvm_term::Pid) -> bool {
    for _ in 0..400 {
        if sched
            .test_with_resident(watcher, |p| {
                p.inbox.message_len() > 0 || !matches!(p.status, ProcessStatus::Waiting)
            })
            .unwrap_or(false)
        {
            return true;
        }
        match sched.run_one() {
            // Selected source preparation and owner service may temporarily
            // leave no runnable bytecode before their accepted wake arrives.
            RunResult::Drained => sched.park_for_io_public(1),
            RunResult::Exception(pid, error) => {
                if let dreamvm_sched::SchedulerRunError::OwnedUncaughtException(exception) = &error
                {
                    panic!(
                        "process {pid:?} raised {:?}, reason {:?}, stack {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone())
                    );
                }
                panic!("process {pid:?} raised {error:?}");
            }
            _ => {}
        }
    }
    // One last look after the loop.
    sched
        .test_with_resident(watcher, |p| {
            p.inbox.message_len() > 0 || !matches!(p.status, ProcessStatus::Waiting)
        })
        .unwrap_or(false)
}

fn on_beam_stack(run: fn()) {
    std::thread::Builder::new()
        .name("kill-trap-parked".into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(run)
        .expect("spawn real BEAM driver")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

/// THE CONTRACT: an unconditional `kill` to a trap-parked process terminates it
/// with NO user code run -- the continuation after the trapping call must not
/// execute, so the watcher's mailbox stays EMPTY.
#[test]
fn a_kill_signal_to_a_trap_parked_process_runs_no_continuation() {
    on_beam_stack(a_kill_signal_to_a_trap_parked_process_runs_no_continuation_on_beam_stack);
}

fn a_kill_signal_to_a_trap_parked_process_runs_no_continuation_on_beam_stack() {
    let (mut sched, victim, watcher) = park_a_victim(false);

    queue_fatal_exit(&sched, &watcher, &victim, "kill");

    let received = drive_and_watch(&mut sched, &watcher);

    let status = sched.test_with_resident(&victim, |p| p.status.clone());
    assert!(
        sched
            .test_with_resident(&victim, |p| {
                matches!(p.status, ProcessStatus::Exited | ProcessStatus::Exiting(_))
            })
            .unwrap_or(true),
        "an unconditional kill must terminate the trap-parked victim; status={status:?}"
    );
    assert!(
        !received,
        "BEAM-COMPAT: `exit(Pid, kill)` is unconditional and untrappable -- no user \
         code may run in the target after it. The watcher received the victim's \
         continuation message, i.e. the exit-interrupt path resumed a process it \
         was required to kill."
    );
}

/// The same for an abnormal exit to a NON-trapping process: also fatal, also no
/// continuation. (This is the arm ADR 0030's own comment describes -- "a
/// non-trapping process dies at signal handling even mid-op" -- and which the
/// pre-fix code did not honour.)
#[test]
fn an_abnormal_exit_to_a_non_trapping_parked_process_runs_no_continuation() {
    on_beam_stack(
        an_abnormal_exit_to_a_non_trapping_parked_process_runs_no_continuation_on_beam_stack,
    );
}

fn an_abnormal_exit_to_a_non_trapping_parked_process_runs_no_continuation_on_beam_stack() {
    let (mut sched, victim, watcher) = park_a_victim(false);
    queue_fatal_exit(&sched, &watcher, &victim, "die");

    assert!(
        !drive_and_watch(&mut sched, &watcher),
        "a fatal abnormal exit to a non-trapping process must run no continuation"
    );
}

/// The fix must NOT over-reach: a TRAPPABLE exit (abnormal, to a process with
/// `trap_exit`) is NOT fatal -- the process legitimately survives, the
/// documented promptness deviation applies (the parked op is abandoned so the
/// process can act on the signal), and its continuation DOES run. This pins the
/// boundary between the two behaviours.
#[test]
fn a_trappable_exit_still_abandons_the_trap_and_resumes() {
    on_beam_stack(a_trappable_exit_still_abandons_the_trap_and_resumes_on_beam_stack);
}

fn a_trappable_exit_still_abandons_the_trap_and_resumes_on_beam_stack() {
    let (mut sched, victim, watcher) = park_a_victim(true);
    queue_fatal_exit(&sched, &watcher, &victim, "shutdown");

    assert!(
        drive_and_watch(&mut sched, &watcher),
        "a TRAPPABLE exit must still abandon the parked op and resume the process \
         (the documented promptness deviation) -- its continuation RUNS. The fix \
         must not kill a process that OTP would keep alive."
    );
}
