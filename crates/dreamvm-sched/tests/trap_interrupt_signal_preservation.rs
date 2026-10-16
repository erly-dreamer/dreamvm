//! BEAM-COMPAT: the trap-interrupt path must APPLY the signals it reaches, not
//! consume them looking for an exit.
//!
//! A process parked on an async operation (`TrapWaiting`) is interrupted by a
//! fatal signal through `interrupt_trap_with_exit_signal`. That path used to
//! pop every queued signal, inspect only `Signal::Exit`, and drop the rest on
//! the floor. Two things were lost:
//!
//! 1. **The arrival-ordered prefix ahead of the fatal signal.** OTP's
//!    `erts_proc_sig_handle_incoming` (`erts/emulator/beam/erl_proc_sig_queue.c`)
//!    folds every signal it reaches normally and stops at the one that starts
//!    the exit; `erts_proc_sig_handle_exit` then drains what is LEFT, answering
//!    a queued `MONITOR` and `LINK` with `noproc` and acknowledging a queued
//!    `UNLINK`. Destroying the prefix skipped BOTH halves, so a process that
//!    monitored or linked the parked target while it was dying was never
//!    answered at all, the supervisor-shaped failure: an observer waiting on
//!    a `DOWN` that can no longer arrive parks forever.
//!
//! 2. **`Signal::PortExit` entirely.** `pending_fatal_exit_over` classifies an
//!    abnormal port exit to a non-trapping owner as fatal (OTP
//!    `handle_exit_signal` makes the same receiver-owned decision for a port
//!    source), so it is what routed the process into this path, but the pop
//!    loop matched only `Signal::Exit`, destroyed it, found nothing fatal, and
//!    fell through to the abandon-and-resume arm. The owner SURVIVED a signal
//!    OTP makes fatal, with its parked operation silently abandoned, and ran
//!    the continuation after the trapping call.
//!
//! The instrument is the same as `kill_trap_parked_no_continuation.rs`: a
//! victim parked in a never-resolving trapping BIF whose continuation is a
//! `send` to a watcher. The watcher's mailbox says whether the victim resumed.
//! Relationship outcomes are read from the peer's own signal queue, which is
//! where `ProcessTable::clean_up_exit_relationship_signals` and the exit
//! monitor walk both deliver.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_bif_traits::{
    BifArgs, BifCostMetadata, BifCostModel, BifRegistration, BifVisibility, NativeCall,
    NativeOutcome,
};
use dreamvm_process::{ExitReason, ProcessStatus, ResidentSignalExitOrigin, Signal, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Pid, Ref};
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
fn sender_pid(scheduler: &Scheduler, id: u32) -> Pid {
    scheduler
        .vm_identity_domain()
        .mint_pid(id, 0)
        .expect("valid same-VM source identity")
}

/// Spawn watcher + victim and drive until the victim is trap-parked.
fn park_a_victim(trap_exit: bool) -> (Scheduler, Pid, Pid) {
    let mut sched = Scheduler::new(AtomTable::default(), bif_table_with_park())
        .expect("qualified test VM clock");

    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    for fixture in ["otp/erlang", "otp/erts_internal"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(fixture))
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

/// Raise the port exit through the ordinary selected erlang:exit/2 body.
fn exit_owned_port(scheduler: &mut Scheduler, owner: &Pid) -> dreamvm_term::Port {
    let port = scheduler
        .port_table_mut()
        .register_ram_file(true, owner.clone())
        .expect("admit an actual VM-owned ram-file port");
    let (module, function) = fixture_entry(scheduler, "exit_port");
    let entry = scheduler
        .prepare_selected_direct_entry(
            function,
            &[
                erly_etf::Term::Port(port.to_erly()),
                erly_etf::Term::Atom(Atom::known("badsig")),
            ],
        )
        .expect("admit exact port and reason arguments");
    let caller = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
    for _ in 0..200 {
        match scheduler.run_one() {
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, _)
                if pid == caller =>
            {
                return port;
            }
            RunResult::Exception(pid, error) if pid == caller => {
                let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = error else {
                    panic!("port-exit framework failure: {error:?}")
                };
                let (class, _, reason, stack) = exception.into_parts();
                let reason = dreamvm_etf::owned_to_etf(reason).expect("port-exit owned reason");
                let stack = dreamvm_etf::owned_to_etf(stack).expect("port-exit owned stack");
                panic!("port-exit caller raised {class:?}: {reason:?}, {stack:?}")
            }
            RunResult::Drained => scheduler.park_for_io_public(1),
            _ => {}
        }
    }
    panic!("the selected port-exit caller did not complete within the existing drive bound");
}

fn mint_ref(sched: &Scheduler, id: u32) -> Ref {
    sched
        .vm_identity_domain()
        .mint_ref([id, 0, 0])
        .expect("valid local reference")
}

fn await_relationship_admission(
    sched: &mut Scheduler,
    mut reply: tokio::sync::oneshot::Receiver<
        Result<
            dreamvm_node_substrate::ProcessEffectOutcome,
            dreamvm_node_substrate::ProcessEffectError,
        >,
    >,
) {
    for _ in 0..400 {
        match reply.try_recv() {
            Ok(outcome) => {
                outcome.expect("admit the complete relationship before appending fatal");
                return;
            }
            Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {}
            Err(error) => panic!("relationship acknowledgement closed: {error:?}"),
        }
        if matches!(sched.run_one(), RunResult::Drained) {
            sched.park_for_io_public(1);
        }
    }
    panic!("relationship admission exceeded the existing drive bound");
}

fn take_observed_message(sched: &mut Scheduler, pid: &Pid) -> Option<dreamvm_term::OwnedTerm> {
    match sched.test_take_mailbox_message(pid) {
        Ok(message) => message,
        Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
            dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
        )) => None,
        Err(failure) => panic!("mailbox observation failed: {failure:?}"),
    }
}

/// Observe the actual DOWN after the receiver's canonical signal service.
fn queued_down_reason(sched: &mut Scheduler, observer: &Pid, mref: &Ref) -> Option<erly_etf::Term> {
    for _ in 0..400 {
        if let Some(message) = take_observed_message(sched, observer) {
            let message = dreamvm_etf::owned_to_etf(message).expect("project monitor reply");
            if let erly_etf::Term::Tuple(fields) = &message
                && fields.len() == 5
                && matches!(&fields[0], erly_etf::Term::Atom(atom) if atom.as_str() == "DOWN")
                && fields[1] == erly_etf::Term::Reference(mref.to_erly())
            {
                return Some(fields[4].clone());
            }
            panic!("unexpected monitor reply: {message:?}");
        }
        if matches!(sched.run_one(), RunResult::Drained) {
            sched.park_for_io_public(1);
        }
    }
    None
}

fn atom_name(term: &erly_etf::Term) -> String {
    let erly_etf::Term::Atom(atom) = term else {
        panic!("expected atom reason: {term:?}");
    };
    atom.as_str().to_owned()
}

/// Drive the scheduler, watching the WATCHER at every slot, and report whether
/// it ever received the victim's continuation message.
fn drive_and_watch(sched: &mut Scheduler, watcher: &Pid) -> bool {
    for _ in 0..400 {
        if let Some(message) = take_observed_message(sched, watcher) {
            let message = dreamvm_etf::owned_to_etf(message).expect("watcher continuation payload");
            assert!(
                matches!(&message, erly_etf::Term::Atom(atom) if atom.as_str() == "done"),
                "unexpected watcher message: {message:?}"
            );
            return true;
        }
        match sched.run_one() {
            RunResult::Exception(pid, error) if pid == *watcher => {
                panic!("watcher raised: {error:?}")
            }
            RunResult::Exited(pid, reason, _) if pid == *watcher => {
                panic!("watcher exited before observation: {reason:?}")
            }
            RunResult::Drained => sched.park_for_io_public(1),
            _ => {}
        }
    }
    false
}

/// A `Signal::Monitor` that arrives BEFORE the fatal exit is a real monitor by
/// the time the process dies, so its observer gets the victim's OWN reason.
///
/// OTP: `erts_proc_sig_handle_incoming` applies the monitor, then the exit
/// walk (`erts_continue_exit_process`) fires the DOWN with the exit reason.
#[test]
fn a_monitor_queued_ahead_of_a_fatal_exit_still_answers_its_observer() {
    let (mut sched, victim, _watcher) = park_a_victim(false);
    let observer = quiet_peer(&mut sched);
    let mref = mint_ref(&sched, 41);

    // The origin half exists before its identity-only signal is queued.
    sched.test_with_resident_mut_preserving_membership(&observer, |process| {
        process.rare_mut().monitors_out.insert(
            mref.clone(),
            dreamvm_process::OutgoingMonitorTarget::Pid(victim.clone()),
        );
    });
    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::Monitor {
            ref_id: mref.clone(),
            by: observer.clone(),
            registered_name: None,
        });
    });
    queue_fatal_exit(&sched, &_watcher, &victim, "die");
    sched.wake_for_signal(victim.clone());

    let reason = queued_down_reason(&mut sched, &observer, &mref).expect(
        "the observer must be answered: a monitor request queued ahead of the fatal exit \
         was destroyed by the trap-interrupt drain, so a supervisor waiting on this DOWN \
         parks forever",
    );
    assert_eq!(
        atom_name(&reason),
        "die",
        "an APPLIED monitor reports the dying process's own reason, not `noproc`"
    );
}

/// The complementary half: a `Signal::Monitor` that arrives BEHIND the fatal
/// exit is answered `noproc` by `erts_proc_sig_handle_exit`. This is the
/// contract `ProcessTable::clean_up_exit_relationship_signals` already held and
/// which the fix must leave intact.
#[test]
fn a_monitor_queued_behind_a_fatal_exit_reports_noproc() {
    let (mut sched, victim, _watcher) = park_a_victim(false);
    let observer = quiet_peer(&mut sched);
    let mref = mint_ref(&sched, 42);

    queue_fatal_exit(&sched, &_watcher, &victim, "die");
    sched
        .host_op_sender()
        .send(dreamvm_node_substrate::HostOp::Monitor {
            from: observer.clone(),
            target: dreamvm_node_substrate::HostMonitorTarget::Pid(victim.clone()),
            ref_: mref.clone(),
            deferred: false,
            ack: None,
        })
        .expect("admit later monitor through the same FIFO host ingress");

    let reason = queued_down_reason(&mut sched, &observer, &mref)
        .expect("a monitor request behind the fatal exit is answered at exit cleanup");
    assert_eq!(
        atom_name(&reason),
        "noproc",
        "a monitor the target never reached reports `noproc`"
    );
}

/// A `Signal::Link` queued ahead of the fatal exit becomes a real link, so the
/// linker receives the victim's exit rather than silence.
#[test]
fn a_link_queued_ahead_of_a_fatal_exit_still_reaches_the_linker() {
    let (mut sched, victim, _watcher) = park_a_victim(false);
    let linker = quiet_peer(&mut sched);
    sched.test_with_resident_mut_preserving_membership(&linker, |process| {
        process.flags.trap_exit = true;
    });

    // Retain the producer's origin half while the target half remains queued.
    sched.test_with_resident_mut_preserving_membership(&linker, |process| {
        process.rare_mut().links.insert(victim.clone());
    });
    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::link(linker.clone()));
    });
    queue_fatal_exit(&sched, &_watcher, &victim, "die");
    sched.wake_for_signal(victim.clone());

    let mut reason = None;
    for _ in 0..400 {
        if let Some(message) = take_observed_message(&mut sched, &linker) {
            let message = dreamvm_etf::owned_to_etf(message).expect("project linked EXIT");
            let erly_etf::Term::Tuple(fields) = &message else {
                panic!("linked EXIT must be a tuple");
            };
            assert_eq!(fields.len(), 3);
            assert!(matches!(&fields[0], erly_etf::Term::Atom(atom) if atom.as_str() == "EXIT"));
            reason = Some(fields[2].clone());
            break;
        }
        if matches!(sched.run_one(), RunResult::Drained) {
            sched.park_for_io_public(1);
        }
    }
    let reason = reason.expect("an applied link must publish its actual EXIT");
    assert_eq!(
        atom_name(&reason),
        "die",
        "an APPLIED link propagates the dying process's own reason"
    );
}

/// A `Signal::Unlink` queued ahead of the fatal exit is still acknowledged.
/// OTP `erts_proc_sig_handle_exit` replies with the correlated
/// `ERTS_SIG_Q_OP_UNLINK_ACK`; applying the unlink first reaches the same
/// acknowledgement through the ordinary drain.
#[test]
fn an_unlink_queued_ahead_of_a_fatal_exit_is_still_acknowledged() {
    let (mut sched, victim, watcher) = park_a_victim(false);
    let unlinker = quiet_peer(&mut sched);

    // Retain the exact origin of the pending handshake. The target has already
    // removed its half, so its later exit cannot clear this state via a link.
    sched.test_with_resident_mut_preserving_membership(&unlinker, |process| {
        process.rare_mut().links.insert(victim.clone());
        process
            .rare_mut()
            .links_unlinking
            .insert(victim.clone(), 4242);
    });

    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::Unlink {
            from: unlinker.clone(),
            id: 4242,
        });
    });
    queue_fatal_exit(&sched, &watcher, &victim, "die");
    sched.wake_for_signal(victim.clone());

    for _ in 0..400 {
        if matches!(sched.run_one(), RunResult::Drained) {
            sched.park_for_io_public(1);
        }
        if sched
            .test_with_resident(&unlinker, |process| {
                !process.rare_opt().is_some_and(|rare| {
                    rare.links.contains(&victim) || rare.links_unlinking.contains_key(&victim)
                })
            })
            .unwrap_or(false)
            && sched.test_with_resident(&victim, |_| ()).is_none()
        {
            break;
        }
    }
    sched
        .test_with_resident(&unlinker, |process| {
            let rare = process
                .rare_opt()
                .expect("the unlinker owns its original handshake");
            assert!(!rare.links.contains(&victim));
            assert!(!rare.links_unlinking.contains_key(&victim));
        })
        .expect("the unlinker is still alive");
    assert!(sched.test_with_resident(&victim, |_| ()).is_none());
    assert!(!drive_and_watch(&mut sched, &watcher));
}

/// THE PORT ARM: an abnormal `Signal::PortExit` to a NON-trapping owner is
/// fatal (OTP `handle_exit_signal` makes the same decision for a port source as
/// for a process source). A trap-parked owner must die where it stands, with no
/// continuation, not survive with its parked operation quietly abandoned.
#[test]
fn a_port_exit_to_a_parked_non_trapping_owner_is_fatal() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("port settlement runtime");
    let _runtime = runtime.enter();
    let (mut sched, victim, watcher) = park_a_victim(false);
    exit_owned_port(&mut sched, &victim);

    // Read the disposition AT THE SIGNAL, before anything is driven: the port
    // exit must have ended the owner here. A resumed owner would run to the end
    // of `run/1` and exit `normal`, which looks the same afterwards.
    let status = sched.test_with_resident(&victim, |process| process.status.clone());
    assert!(
        sched
            .test_with_resident(&victim, |process| {
                matches!(
                    process.status,
                    ProcessStatus::Exited | ProcessStatus::Exiting(_)
                )
            })
            .unwrap_or(true),
        "an abnormal port exit must terminate its non-trapping owner where it stands, not \
         resume it; status at the signal was {status:?}"
    );
    assert!(
        !drive_and_watch(&mut sched, &watcher),
        "BEAM-COMPAT: the owner ran its continuation after a signal OTP makes fatal, the \
         trap-interrupt drain popped the port exit, matched only `Signal::Exit`, and \
         resumed a process it was required to kill"
    );
}

/// The port exit's reason reaches the owner's observers: `badsig`, not the
/// `normal` a resumed owner would report on falling out of its function.
#[test]
fn a_port_exit_reports_its_own_reason_to_the_owners_monitor() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("port settlement runtime");
    let _runtime = runtime.enter();
    let (mut sched, victim, _watcher) = park_a_victim(false);
    let observer = quiet_peer(&mut sched);
    let mref = mint_ref(&sched, 43);
    let (ack, reply) = dreamvm_node_substrate::ProcessEffectAck::channel();
    sched
        .host_op_sender()
        .send(dreamvm_node_substrate::HostOp::Monitor {
            from: observer.clone(),
            target: dreamvm_node_substrate::HostMonitorTarget::Pid(victim.clone()),
            ref_: mref.clone(),
            deferred: false,
            ack: Some(ack),
        })
        .expect("admit the complete monitor before the fatal signal");
    await_relationship_admission(&mut sched, reply);
    exit_owned_port(&mut sched, &victim);

    let reason = queued_down_reason(&mut sched, &observer, &mref).unwrap_or_else(|| {
        let owner = sched.test_with_resident(&victim, |process| {
            (
                process.status.clone(),
                process.has_pending_owner_exit_reason(),
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.monitors_in.contains_key(&mref)),
            )
        });
        let observer_state = sched.test_with_resident(&observer, |process| {
            (
                process.status.clone(),
                process
                    .rare_opt()
                    .is_some_and(|rare| rare.monitors_out.contains_key(&mref)),
                process.has_staged_arrival(),
                process.resident_signal_fold_request().is_some(),
                process
                    .inbox
                    .signal_iter()
                    .next()
                    .map(|signal| match signal {
                        Signal::Down { .. } => "Down",
                        _ => "other",
                    }),
            )
        });
        panic!(
            "port owner's DOWN missing: owner={owner:?}, observer={observer_state:?}, {}",
            sched.render_process_snapshot()
        );
    });
    assert_eq!(
        atom_name(&reason),
        "badsig",
        "the owner dies of the port's reason"
    );
}

/// The boundary the fix must not cross: a port exit whose owner TRAPS exits is
/// not fatal, so it is not an interrupt at all. The owner stays parked on its
/// operation, exactly as a trapped linked process exit does. Owner service may
/// convert the port exit into its mailbox message without resuming the body.
#[test]
fn a_port_exit_to_a_parked_trapping_owner_leaves_it_parked() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("port settlement runtime");
    let _runtime = runtime.enter();
    let (mut sched, victim, watcher) = park_a_victim(true);
    let port = exit_owned_port(&mut sched, &victim);

    assert!(
        !drive_and_watch(&mut sched, &watcher),
        "a trapping owner keeps its in-flight operation after the port exit"
    );
    assert_eq!(
        sched.test_with_resident(&victim, |process| process.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "a trapped port exit must not interrupt the parked operation"
    );
    let message = (0..400)
        .find_map(|_| take_observed_message(&mut sched, &victim))
        .expect("the original port EXIT remains queued during I/O");
    assert_eq!(
        dreamvm_etf::owned_to_etf(message).expect("project original port EXIT"),
        erly_etf::Term::Tuple(vec![
            erly_etf::Term::Atom(Atom::known("EXIT")),
            erly_etf::Term::Port(port.to_erly()),
            erly_etf::Term::Atom(Atom::known("badsig")),
        ])
    );
    assert!(take_observed_message(&mut sched, &victim).is_none());
    assert_eq!(
        sched.test_with_resident(&victim, |process| process.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "observing the queued EXIT does not resume its native operation"
    );
}

/// The pre-existing kill contract still holds: a fatal exit kills the parked
/// victim and its continuation never runs. Re-asserted here because the fix
/// replaced the loop that enforced it.
#[test]
fn a_fatal_exit_still_kills_the_parked_victim_without_a_continuation() {
    let (mut sched, victim, watcher) = park_a_victim(false);
    let from = sender_pid(&sched, 905);
    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::Exit {
            origin: ResidentSignalExitOrigin::LocalSource,
            from,
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
    });
    sched.wake_for_signal(victim.clone());

    assert!(
        !drive_and_watch(&mut sched, &watcher),
        "an unconditional kill runs no continuation"
    );
    assert!(
        sched
            .test_with_resident(&victim, |process| {
                matches!(
                    process.status,
                    ProcessStatus::Exited | ProcessStatus::Exiting(_)
                )
            })
            .unwrap_or(true),
        "an unconditional kill terminates the trap-parked victim"
    );
}

/// A queued system-task request is answered too. DREAM's exit walk replies
/// `false` to every system task the target never completed, reading them off
/// the process itself, so a request popped and destroyed before that walk runs
/// is out of its reach: an async `erlang:garbage_collect/2` caller is left
/// waiting for a reply that can no longer come. OTP holds the same obligation
/// from the other side, `erts_proc_sig_handle_exit` runs `handle_rpc` for a
/// queued RPC signal rather than releasing it.
#[test]
fn a_system_task_queued_ahead_of_a_fatal_exit_still_answers_its_requester() {
    let (mut sched, victim, watcher) = park_a_victim(false);
    let requester = quiet_peer(&mut sched);
    let collections_before = sched.vm_registries().gc_accounting.totals().0;
    assert!(sched.test_request_major_gc(&victim, &requester, 44));
    // Append an ordinary fatal scalar before any driver turn. Unlike kill,
    // system_limit preserves the arrival-ordered prefix under test.
    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::Exit {
            origin: ResidentSignalExitOrigin::LocalSource,
            from: watcher,
            reason: ExitReason::SystemLimit,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
    });
    sched.wake_for_signal(victim.clone());
    let mut reply = None;
    for _ in 0..400 {
        if let Some(message) = take_observed_message(&mut sched, &requester) {
            reply = Some(dreamvm_etf::owned_to_etf(message).expect("system-task reply"));
            break;
        }
        match sched.run_one() {
            RunResult::Exception(pid, error) if pid == requester => {
                panic!("requester raised before its reply: {error:?}");
            }
            RunResult::Exited(pid, reason, _) if pid == requester => {
                panic!("requester exited before its reply: {reason:?}");
            }
            RunResult::Drained => sched.park_for_io_public(1),
            _ => {}
        }
    }
    let reply = reply.expect("the requester must receive its actual failed system-task reply");
    let erly_etf::Term::Tuple(fields) = &reply else {
        panic!("system-task reply must be a tuple: {reply:?}");
    };
    assert_eq!(fields.len(), 3);
    assert_eq!(atom_name(&fields[0]), "garbage_collect");
    let request_id = match &fields[1] {
        erly_etf::Term::SmallInteger(value) => i64::from(*value),
        erly_etf::Term::Integer(value) => i64::from(*value),
        other => panic!("unexpected system-task request identity: {other:?}"),
    };
    assert_eq!(request_id, 44);
    assert_eq!(atom_name(&fields[2]), "false");
    assert_eq!(
        sched.vm_registries().gc_accounting.totals().0,
        collections_before,
        "the queued request must not complete a collection before the fatal exit"
    );
}
