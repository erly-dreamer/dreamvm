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
//!    answered at all -- the supervisor-shaped failure: an observer waiting on
//!    a `DOWN` that can no longer arrive parks forever.
//!
//! 2. **`Signal::PortExit` entirely.** `pending_fatal_exit_over` classifies an
//!    abnormal port exit to a non-trapping owner as fatal (OTP
//!    `handle_exit_signal` makes the same receiver-owned decision for a port
//!    source), so it is what routed the process into this path -- but the pop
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
use dreamvm_bif_erlang::{BifFn, BifTable};
use dreamvm_error::NativeOutcome;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, ModuleValue, Operand,
    PortableModuleAtomImage, Register,
};
use dreamvm_process::{ExitReason, GcRequest, ProcessStatus, Signal, SpawnOpts, SystemTaskKind};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Pid, Ref, ReprView, Term};
use erly_symbols::Atom;

/// A BIF that parks forever: it returns a `Trap` future that never resolves.
/// The purest stand-in for "blocked in a dirty NIF / socket read".
fn never_resolving_bif(_args: &[Term]) -> NativeOutcome {
    NativeOutcome::Trap(Box::pin(std::future::pending()))
}

fn bif_table_with_park() -> BifTable {
    let mut t = BifTable::new();
    let f: BifFn = never_resolving_bif;
    t.extend_entries(std::iter::once(dreamvm_error::BifRegistration::manual(
        "test_park",
        "park",
        0u32,
        0u32,
        f,
        dreamvm_error::BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )));
    t
}

/// `victim:run/1` -- park in the trapping BIF, then SEND `done` to the watcher
/// pid passed in X[0]. The send is the CONTINUATION: a signal OTP treats as
/// fatal must stop execution before it.
fn victim_module(
    scheduler: &mut Scheduler,
) -> (
    std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let canonical = ["victim", "run", "test_park", "park", "done"]
        .map(|name| name.parse::<Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [
        module_atom,
        function_atom,
        park_module_atom,
        park_function_atom,
        done_atom,
    ] = &canonical;
    let mod_idx = atom_image.locus_of(module_atom).expect("module locus");
    let fun_locus = atom_image.locus_of(function_atom).expect("function locus");
    let park_mod = atom_image
        .locus_of(park_module_atom)
        .expect("park module locus");
    let park_fun = atom_image
        .locus_of(park_function_atom)
        .expect("park function locus");
    let done_idx = atom_image.locus_of(done_atom).expect("done locus");
    let fun_idx = scheduler.atom_table().intern("run").expect("intern");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Allocate {
            stack_need: 1,
            live: 1,
        },
        Instruction::Move {
            src: Operand::Register(Register::X(0)),
            dst: Register::Y(0),
        },
        Instruction::CallExt {
            arity: 0,
            dest: ExtFunc {
                module: park_mod,
                function: park_fun,
                arity: 0,
                bif_slot: None,
            },
        },
        // ---- THE CONTINUATION ----
        Instruction::Move {
            src: Operand::Register(Register::Y(0)),
            dst: Register::X(0),
        },
        Instruction::Move {
            src: Operand::Literal(Box::new(ModuleValue::Atom(done_idx))),
            dst: Register::X(1),
        },
        Instruction::Send,
        Instruction::Deallocate { n: 1 },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        mod_idx,
        vec![FunctionIr {
            name: fun_locus,
            arity: 1,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact victim owner");
    (module, fun_idx)
}

/// `watcher:run/0` -- park on an empty `receive`. Its mailbox is the
/// instrument: anything the victim's continuation sends lands here.
fn watcher_module(
    scheduler: &mut Scheduler,
) -> (
    std::sync::Arc<dreamvm_code_server::ActivatedExecutionModule>,
    AtomIndex,
) {
    let canonical =
        ["watcher", "run", "ok"].map(|name| name.parse::<Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [module_atom, function_atom, ok_atom] = &canonical;
    let mod_idx = atom_image.locus_of(module_atom).expect("module locus");
    let fun_locus = atom_image.locus_of(function_atom).expect("function locus");
    let ok_idx = atom_image.locus_of(ok_atom).expect("ok locus");
    let fun_idx = scheduler.atom_table().intern("run").expect("intern");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Move {
            src: Operand::Literal(Box::new(ModuleValue::Atom(ok_idx))),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    label_offsets.insert(Label(2), 5);
    let module = DreamModule::with_defaults(
        atom_image,
        mod_idx,
        vec![FunctionIr {
            name: fun_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact watcher owner");
    (module, fun_idx)
}

fn sender_pid(n: u32) -> Pid {
    let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
    Pid::external(erly_symbols::Pid::new(node, n, 0, 0))
}

/// Spawn watcher + victim and drive until the victim is trap-parked.
fn park_a_victim(trap_exit: bool) -> (Scheduler, Pid, Pid) {
    let mut sched = Scheduler::new(AtomTable::default(), bif_table_with_park());

    let (w_mod, w_fun) = watcher_module(&mut sched);
    let watcher = sched.spawn_activated_module(
        w_mod,
        EntryPoint {
            function: w_fun,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let (v_mod, v_fun) = victim_module(&mut sched);
    let victim = sched.spawn_activated_module(
        v_mod,
        EntryPoint {
            function: v_fun,
            args: vec![Term::pid(watcher.clone())],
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

/// A table-resident peer with no interpreter task: it never runs, so anything
/// delivered to it stays in its signal queue where the test can read it.
fn quiet_peer(sched: &mut Scheduler) -> Pid {
    sched.test_admit_resident(SpawnOpts::default())
}

fn atom_term(sched: &Scheduler, name: &str) -> Term {
    Term::atom_indexed(sched.atom_table().intern(name).expect("intern"))
}

fn fatal_exit(sched: &Scheduler, from: u32, reason: &str) -> Signal {
    Signal::Exit {
        from: sender_pid(from),
        reason: ExitReason::Abnormal(atom_term(sched, reason)),
        link_exit: false,
        normal_kills: false,
        trace_token: None,
        priority: false,
    }
}

fn mint_ref(sched: &Scheduler, id: u32) -> Ref {
    sched
        .vm_identity_domain()
        .mint_ref([id, 0, 0])
        .expect("valid local reference")
}

/// The reason of the first `Signal::Down` queued for `observer` under `mref`.
fn queued_down_reason(sched: &Scheduler, observer: &Pid, mref: &Ref) -> Option<Term> {
    sched.test_with_resident(observer, |process| {
        process.inbox.signal_iter().find_map(|signal| match signal {
            Signal::Down { ref_id, reason, .. } if ref_id == mref => Some(reason.clone()),
            _ => None,
        })
    })?
}

fn atom_name(term: &Term) -> String {
    match term.view() {
        ReprView::Atom(a) => a.atom().as_str().to_owned(),
        other => panic!("expected an atom, got {other:?}"),
    }
}

/// Drive the scheduler, watching the WATCHER at every slot, and report whether
/// it ever received the victim's continuation message.
fn drive_and_watch(sched: &mut Scheduler, watcher: &Pid) -> bool {
    for _ in 0..400 {
        if sched
            .test_with_resident(watcher, |process| {
                process.inbox.message_len() > 0 || !matches!(process.status, ProcessStatus::Waiting)
            })
            .unwrap_or(false)
        {
            return true;
        }
        if let RunResult::Drained = sched.run_one() {
            break;
        }
    }
    sched
        .test_with_resident(watcher, |process| {
            process.inbox.message_len() > 0 || !matches!(process.status, ProcessStatus::Waiting)
        })
        .unwrap_or(false)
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

    let exit = fatal_exit(&sched, 901, "die");
    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::Monitor {
            ref_id: mref.clone(),
            by: observer.clone(),
            registered_name: None,
        });
        process.push_signal(exit);
    });
    sched.wake_for_signal(victim.clone());

    let reason = queued_down_reason(&sched, &observer, &mref).expect(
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

    let exit = fatal_exit(&sched, 902, "die");
    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(exit);
        process.push_signal(Signal::Monitor {
            ref_id: mref.clone(),
            by: observer.clone(),
            registered_name: None,
        });
    });
    sched.wake_for_signal(victim.clone());

    let reason = queued_down_reason(&sched, &observer, &mref)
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

    let exit = fatal_exit(&sched, 903, "die");
    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::Link {
            from: linker.clone(),
        });
        process.push_signal(exit);
    });
    sched.wake_for_signal(victim.clone());

    let reason = sched
        .test_with_resident(&linker, |process| {
            process.inbox.signal_iter().find_map(|signal| match signal {
                Signal::Exit {
                    reason: ExitReason::Abnormal(term),
                    link_exit: true,
                    ..
                } => Some(term.clone()),
                _ => None,
            })
        })
        .expect("the linker is still alive")
        .expect(
            "the linker must be told: a link request queued ahead of the fatal exit was \
             destroyed by the trap-interrupt drain, so the linker holds a half-link to a \
             dead process and is never notified",
        );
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
    let (mut sched, victim, _watcher) = park_a_victim(false);
    let unlinker = quiet_peer(&mut sched);

    let exit = fatal_exit(&sched, 904, "die");
    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::Unlink {
            from: unlinker.clone(),
            id: 4242,
        });
        process.push_signal(exit);
    });
    sched.wake_for_signal(victim.clone());

    assert!(
        sched
            .test_with_resident(&unlinker, |process| {
                process
                    .inbox
                    .signal_iter()
                    .any(|signal| matches!(signal, Signal::UnlinkAck { id: 4242, .. }))
            })
            .expect("the unlinker is still alive"),
        "the unlink acknowledgement must still be sent: destroying the request leaves the \
         unlinker's `links_unlinking` entry pending forever"
    );
}

/// THE PORT ARM: an abnormal `Signal::PortExit` to a NON-trapping owner is
/// fatal (OTP `handle_exit_signal` makes the same decision for a port source as
/// for a process source). A trap-parked owner must die where it stands, with no
/// continuation -- not survive with its parked operation quietly abandoned.
#[test]
fn a_port_exit_to_a_parked_non_trapping_owner_is_fatal() {
    let (mut sched, victim, watcher) = park_a_victim(false);
    let port = sched
        .vm_identity_domain()
        .mint_port(77)
        .expect("valid local port");
    let badsig = atom_term(&sched, "badsig");

    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::PortExit {
            from: port,
            reason: ExitReason::Abnormal(badsig),
        });
    });
    sched.wake_for_signal(victim.clone());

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
        "BEAM-COMPAT: the owner ran its continuation after a signal OTP makes fatal -- the \
         trap-interrupt drain popped the port exit, matched only `Signal::Exit`, and \
         resumed a process it was required to kill"
    );
}

/// The port exit's reason reaches the owner's observers: `badsig`, not the
/// `normal` a resumed owner would report on falling out of its function.
#[test]
fn a_port_exit_reports_its_own_reason_to_the_owners_monitor() {
    let (mut sched, victim, _watcher) = park_a_victim(false);
    let observer = quiet_peer(&mut sched);
    let mref = mint_ref(&sched, 43);
    let port = sched
        .vm_identity_domain()
        .mint_port(79)
        .expect("valid local port");
    let badsig = atom_term(&sched, "badsig");

    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::Monitor {
            ref_id: mref.clone(),
            by: observer.clone(),
            registered_name: None,
        });
        process.push_signal(Signal::PortExit {
            from: port,
            reason: ExitReason::Abnormal(badsig),
        });
    });
    sched.wake_for_signal(victim.clone());

    let reason = queued_down_reason(&sched, &observer, &mref)
        .expect("the owner's observer must be told the owner died");
    assert_eq!(
        atom_name(&reason),
        "badsig",
        "the owner dies of the port's reason"
    );
}

/// The boundary the fix must not cross: a port exit whose owner TRAPS exits is
/// not fatal, so it is not an interrupt at all. The owner stays parked on its
/// operation, exactly as a trapped linked process exit does, and the port exit
/// waits its turn in the queue.
#[test]
fn a_port_exit_to_a_parked_trapping_owner_leaves_it_parked() {
    let (mut sched, victim, watcher) = park_a_victim(true);
    let port = sched
        .vm_identity_domain()
        .mint_port(78)
        .expect("valid local port");
    let badsig = atom_term(&sched, "badsig");

    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::PortExit {
            from: port,
            reason: ExitReason::Abnormal(badsig),
        });
    });
    sched.wake_for_signal(victim.clone());

    assert!(
        !drive_and_watch(&mut sched, &watcher),
        "a trapping owner keeps its in-flight operation: the port exit becomes an \
         `{{'EXIT', Port, badsig}}` message when the operation completes"
    );
    assert_eq!(
        sched.test_with_resident(&victim, |process| process.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "a trapped port exit must not interrupt the parked operation"
    );
    assert!(
        sched
            .test_with_resident(&victim, |process| {
                process
                    .inbox
                    .signal_iter()
                    .any(|signal| matches!(signal, Signal::PortExit { .. }))
            })
            .expect("the trapping owner survives"),
        "the port exit stays queued behind the in-flight operation"
    );
}

/// The pre-existing kill contract still holds: a fatal exit kills the parked
/// victim and its continuation never runs. Re-asserted here because the fix
/// replaced the loop that enforced it.
#[test]
fn a_fatal_exit_still_kills_the_parked_victim_without_a_continuation() {
    let (mut sched, victim, watcher) = park_a_victim(false);
    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::Exit {
            from: sender_pid(905),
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
/// from the other side -- `erts_proc_sig_handle_exit` runs `handle_rpc` for a
/// queued RPC signal rather than releasing it.
#[test]
fn a_system_task_queued_ahead_of_a_fatal_exit_still_answers_its_requester() {
    let (mut sched, victim, _watcher) = park_a_victim(false);
    let requester = quiet_peer(&mut sched);
    let request_id = mint_ref(&sched, 44);

    let exit = fatal_exit(&sched, 906, "die");
    sched.test_with_resident_mut_preserving_membership(&victim, |process| {
        process.push_signal(Signal::SystemTask {
            request_id: Term::reference(request_id),
            requester: requester.clone(),
            kind: SystemTaskKind::GarbageCollect {
                mode: GcRequest::Major,
            },
        });
        process.push_signal(exit);
    });
    sched.wake_for_signal(victim.clone());

    let answered = sched
        .test_with_resident(&requester, |process| {
            process
                .inbox
                .peek_all()
                .iter()
                .any(|message| match message.view() {
                    ReprView::Tuple(fields) if fields.len() == 3 => {
                        atom_name(&fields[0]) == "garbage_collect"
                            && atom_name(&fields[2]) == "false"
                    }
                    _ => false,
                })
        })
        .expect("the requester is still alive");
    assert!(
        answered,
        "the requester must be told its system task will not run"
    );
}
