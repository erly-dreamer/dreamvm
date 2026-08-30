//! Integration tests for the signal-drain + scheduler signal-wakeup symmetry.
//!
//! # What these tests cover
//!
//! `Scheduler::run_one` drains `signal_wakeups` from `ProcessBifCtx` after
//! each slot (mirroring `erts_proc_notify_new_sig` in `erl_proc_sig_queue.c`).
//! `dispatch_loop` drains the per-process signal queue at every `LoopRec`
//! boundary (mirroring `erts_proc_sig_receive_helper` at `msg_instrs.tab:88`).
//!
//! Both paths were previously dead in production code: no production path
//! called `Process::push_signal` or populated `signal_wakeups`. These tests
//! exercise the end-to-end cycle:
//!
//! 1. A process enters a receive (`LoopRec` -> `Wait`), parking itself.
//! 2. An `Exit` signal is pushed directly into its signal queue.
//! 3. The process is re-enqueued via `Scheduler::wake_for_signal`.
//! 4. On the next slot the resumed process hits `LoopRec`, drains the signal,
//!    and either dies (trap_exit = false) or converts the signal to a mailbox
//!    message and returns normally (trap_exit = true).
//!
//! # OTP citations
//!
//! - Signal drain at LoopRec: `erts_proc_sig_receive_helper` in
//!   `erl_proc_sig_queue.c:7716`, called from `msg_instrs.tab:88`.
//! - Wakeup on signal enqueue: `erts_proc_notify_new_sig` in
//!   `erl_proc_sig_queue.c`.
//! - Exit signal routing: `handle_exit_signal` in
//!   `erl_proc_sig_queue.c:4633` (trap_exit gate at line 4741).

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{
    DreamModule, ExtFunc, FunctionIr, Instruction, Label, LabelOffsets, ModuleValue, Operand,
    PortableModuleAtomImage, Register,
};
use dreamvm_process::{
    ExitReason, GcRequest, ProcessStatus, Signal, SpawnIntent, SpawnOpts, SystemTaskKind,
};
use dreamvm_sched::{EntryPoint, InterpError, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Pid, ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Build a `DreamModule` that enters a receive, accepts any message, and
/// returns `ok`.
///
/// Bytecode layout:
/// ```
/// Label(1)  <- function entry
///   LoopRec { fail: Label(2), dst: X(0) }   <- peek mailbox; jump to L2 if empty
///   RemoveMessage                             <- consume the peeked message
///   Move { src: Atom(ok), dst: X(0) }        <- return value
///   Return
/// Label(2)  <- no message: park
///   Wait { start: Label(1) }                 <- resume at LoopRec
/// ```
///
/// The process parks at `Wait` if the mailbox is empty on first entry, or
/// after each unsuccessful pattern match.  Signal drain happens at `LoopRec`
/// (before the mailbox scan).
fn receive_any_module(
    scheduler: &mut Scheduler,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    let canonical =
        ["recv_test", "run", "ok"].map(|name| name.parse::<Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [module_atom, function_atom, ok_atom] = &canonical;
    let mod_name = atom_image.locus_of(module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(function_atom).expect("function locus");
    let ok_locus = atom_image.locus_of(ok_atom).expect("ok locus");
    let func_name = scheduler.atom_table().intern("run").expect("intern");

    // Instruction offsets (0-indexed):
    //   0: Label(1)
    //   1: LoopRec { fail: Label(2), dst: X(0) }
    //   2: RemoveMessage
    //   3: Move { src: Atom(ok), dst: X(0) }
    //   4: Return
    //   5: Label(2)
    //   6: Wait { start: Label(1) }
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Move {
            src: Operand::Literal(Box::new(ModuleValue::Atom(ok_locus))),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }

    let module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );

    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact receive owner");
    (module, func_name)
}

/// Build a `DreamModule` that loops forever WITHOUT ever entering a receive.
///
/// Bytecode layout:
/// ```
/// Label(1)  <- function entry
///   Jump Label(1)   <- tight loop; never reaches a LoopRec
/// ```
///
/// This is the A.15 scenario: a process that never reaches `LoopRec` would,
/// before A.15, ignore a queued abnormal Exit signal indefinitely. With the
/// reduction-boundary signal check, the signal is handled at the slot boundary
/// and a non-trap process dies.
fn spin_forever_module(
    scheduler: &mut Scheduler,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    let module_atom: Atom = "spin_test".parse().expect("module atom");
    let function_atom: Atom = "run".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let func_name = scheduler.atom_table().intern("run").expect("intern");

    // `Label(1); CallOnly Label(1)` -- the self tail call `run() -> run().`
    // compiles to. Reductions are charged per call, so the tail call is what
    // makes the slot end on the reduction boundary this test is about; a bare
    // `Jump` charges nothing and would fall through to the interpreter's
    // `SLOT_STEP_CAP` safety valve instead.
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallOnly {
            arity: 0,
            label: Label(1),
        },
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }

    let module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: function_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );

    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact spin owner");
    (module, func_name)
}

/// Make a fresh `ErlPid` from the nonode@nohost atom for use as a signal sender.
fn dummy_sender_pid(n: u32) -> dreamvm_term::Pid {
    let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
    let erl_pid = erly_symbols::Pid::new(node, n, 0, 0);
    dreamvm_term::Pid::external(erl_pid)
}

/// Build a scheduler with default atom table and BIF table.
fn make_scheduler() -> Scheduler {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    Scheduler::new(atom_table, bif_table)
}

/// Build `system_task_wake:run/3`:
///
/// ```erlang
/// run(Target, Priority, Request) ->
///     ok = erts_internal:request_system_task(Target, Priority, Request),
///     receive Reply -> Reply end.
/// ```
///
/// The BIF appends the target to the current slot's `signal_wakeups` vector.
/// The receive keeps the requester live so the tagged reply remains observable
/// and isolates the in-slot target wake from the table-level target wake path.
fn request_system_task_module(
    scheduler: &mut Scheduler,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    let canonical = [
        "system_task_wake",
        "run",
        "erts_internal",
        "request_system_task",
    ]
    .map(|name| name.parse::<Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [module_atom, function_atom, erts_atom, request_atom] = &canonical;
    let module = atom_image.locus_of(module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(function_atom).expect("function locus");
    let erts_internal = atom_image.locus_of(erts_atom).expect("erts locus");
    let request_system_task = atom_image.locus_of(request_atom).expect("request locus");
    let function = scheduler
        .atom_table()
        .intern("run")
        .expect("intern function");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallExt {
            arity: 3,
            dest: ExtFunc {
                module: erts_internal,
                function: request_system_task,
                arity: 3,
                bif_slot: None,
            },
        },
        Instruction::Label { n: 2 },
        Instruction::LoopRec {
            fail: Label(3),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
        Instruction::Return,
        Instruction::Label { n: 3 },
        Instruction::Wait { start: Label(2) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (offset, instruction) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instruction {
            label_offsets.insert(Label(*n), offset);
        }
    }
    let module = DreamModule::with_defaults(
        atom_image,
        module,
        vec![FunctionIr {
            name: function_locus,
            arity: 3,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate exact system task owner");
    (module, function)
}

// ---------------------------------------------------------------------------
// Test 1: trap_exit = false  ->  process dies on Exit signal drain
//
// Scenario:
//   1. Spawn a process running `receive _ -> ok end`.
//   2. Run one slot: the process finds no message, parks (Waiting).
//   3. Push Signal::Exit { from, reason: Abnormal("die"), link_exit: false }
//      into the target's signal queue.
//   4. Call wake_for_signal to re-enqueue the parked process.
//   5. Run one more slot: the process resumes at LoopRec, drains the Exit
//      signal, and dies (deliver_exit_signal returns true for non-trapping
//      abnormal exit -> InterpError::Exception).
//
// Expected: run_one() returns RunResult::Exception for the target PID.
// ---------------------------------------------------------------------------

#[test]
fn signal_drain_exit_kills_non_trapping_waiting_process() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(&mut sched);

    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Slot 1: the process hits LoopRec, finds no message, parks via Wait.
    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Waiting(ref p) if p == &pid),
        "process must park on empty receive; got: {:?}",
        slot1
    );
    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Waiting,
        "process status must be Waiting after parking"
    );

    // Push an abnormal Exit signal directly into the target's signal queue.
    // This simulates what an F1 BIF (erlang:exit/2) would do in production.
    let from = dummy_sender_pid(999);
    let die_reason = {
        let die_idx = sched.atom_table().intern("die").expect("intern");
        ExitReason::Abnormal(Term::atom_indexed(die_idx))
    };
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_signal(Signal::Exit {
                from,
                reason: die_reason,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("target must be resident");

    // Re-enqueue the parked process as if the signal wakeup path fired.
    // In production this is driven by signal_wakeups from ProcessBifCtx;
    // here we call wake_for_signal directly per Scheduler's public API.
    sched.wake_for_signal(pid.clone());

    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Runnable,
        "process must be Runnable after wake_for_signal"
    );

    // Slot 2: process resumes at LoopRec, drains the Exit signal, dies.
    // The exception must carry the SIGNAL's reason (`die`), not a hardcoded
    // `killed` -- otherwise abnormal exits would mislabel link/monitor
    // propagation. (`erl_proc_sig_queue.c:4768-4779` preserves the reason;
    // only `kill` maps to `killed`.)
    let slot2 = sched.run_one();
    match slot2 {
        RunResult::Exception(ref p, InterpError::Exception(ref exc)) if p == &pid => {
            let die_idx = sched.atom_table().intern("die").expect("intern");
            assert_eq!(
                exc.value,
                Term::atom_indexed(die_idx),
                "exit reason must be the signal's `die`, not a hardcoded `killed`"
            );
        }
        other => {
            panic!("process must raise an exit-class exception with reason `die`; got: {other:?}")
        }
    }

    // The process must have been removed from the table by run_one's exit path.
    assert!(
        !sched.test_contains_resident(&pid),
        "exited process must be removed from resident storage"
    );
}

// ---------------------------------------------------------------------------
// Test 2: trap_exit = true  ->  Exit signal converts to message; process exits normally
//
// Scenario:
//   1. Spawn a process running `receive _ -> ok end` with trap_exit = true.
//   2. Run one slot: process parks (Waiting).
//   3. Push Signal::Exit { from, reason: Abnormal("die"), link_exit: false }.
//   4. Call wake_for_signal.
//   5. Run one more slot: LoopRec drains the Exit signal; with trap_exit = true
//      the signal is converted to {'EXIT', From, die} in the mailbox instead
//      of killing the process.  LoopRec then finds the message, RemoveMessage
//      consumes it, and the process returns `ok` normally.
//
// Expected: run_one() returns RunResult::Exited (normal) for the target PID.
// ---------------------------------------------------------------------------

#[test]
fn signal_drain_exit_converts_to_message_when_trap_exit_true() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(&mut sched);

    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Enable trap_exit before the first slot.
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.flags.trap_exit = true;
        })
        .expect("target must be resident");

    // Slot 1: process parks -- trap_exit does not prevent parking (mailbox
    // is empty; the receive still blocks).
    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Waiting(ref p) if p == &pid),
        "trap_exit process must park on empty receive; got: {:?}",
        slot1
    );

    // Push an abnormal Exit signal.
    let from = dummy_sender_pid(998);
    let die_reason = {
        let die_idx = sched.atom_table().intern("die").expect("intern");
        ExitReason::Abnormal(Term::atom_indexed(die_idx))
    };
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_signal(Signal::Exit {
                from,
                reason: die_reason,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("target must be resident");

    // Re-enqueue via the signal wakeup path.
    sched.wake_for_signal(pid.clone());

    // Slot 2: process resumes at LoopRec, drains the Exit signal; with
    // trap_exit = true the signal becomes {'EXIT', From, die} in the mailbox.
    // LoopRec then finds the message, RemoveMessage accepts it, and the
    // process returns `ok` normally.
    let slot2 = sched.run_one();
    assert!(
        matches!(slot2, RunResult::Exited(ref p, ExitReason::Normal, _) if p == &pid),
        "trap_exit process must exit normally after receiving EXIT message; got: {:?}",
        slot2
    );

    assert!(
        !sched.test_contains_resident(&pid),
        "normally-exited process must be removed from resident storage"
    );
}

// ---------------------------------------------------------------------------
// Test 3 (A.15): a non-trap process in a NON-RECEIVING loop dies on an Exit
// signal handled at the reduction boundary -- not only at a receive.
//
// Scenario:
//   1. Spawn a process running `loop -> loop end` (never reaches a receive).
//   2. Run one slot: the process burns its reduction budget and yields
//      (RunResult::Yielded) -- it never parks and never exits on its own.
//   3. Push Signal::Exit { reason: Abnormal("die"), link_exit: false }.
//   4. Run more slots: at the next reduction boundary the dispatch loop drains
//      the signal queue (A.15) and, since trap_exit is false and the reason is
//      abnormal, the process dies.
//
// Before A.15 the signal was only drained at LoopRec, so this loop would spin
// forever and never observe the linked-exit. The bounded slot cap turns that
// regression into a test failure rather than a hang.
//
// OTP: `erts_proc_sig_handle_incoming` is invoked from the scheduler's
// reduction accounting (`erl_process.c`), not only from the receive path.
// ---------------------------------------------------------------------------

#[test]
fn signal_drain_at_reduction_boundary_kills_non_receiving_loop() {
    let mut sched = make_scheduler();
    let (module, func_idx) = spin_forever_module(&mut sched);

    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Slot 1: the tight loop exhausts its budget and yields -- it never parks.
    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Yielded(ref p) if p == &pid),
        "non-receiving loop must yield at the reduction boundary; got: {:?}",
        slot1
    );

    // Push an abnormal Exit signal, as a linked process's death would.
    let from = dummy_sender_pid(997);
    let die_reason = {
        let die_idx = sched.atom_table().intern("die").expect("intern");
        ExitReason::Abnormal(Term::atom_indexed(die_idx))
    };
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_signal(Signal::Exit {
                from,
                reason: die_reason,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("target must be resident");
    // The process is already Runnable (it yielded), so no wake is needed.

    // Drive bounded slots: the process must die at a reduction boundary.
    let mut died = false;
    for _ in 0..4 {
        match sched.run_one() {
            RunResult::Exception(ref p, _) if p == &pid => {
                died = true;
                break;
            }
            RunResult::Yielded(ref p) if p == &pid => continue,
            other => panic!("unexpected run result: {:?}", other),
        }
    }

    assert!(
        died,
        "a non-trap process in a non-receiving loop must die on a queued \
         abnormal Exit signal (A.15 reduction-boundary signal check)"
    );
    assert!(
        !sched.test_contains_resident(&pid),
        "exited process must be removed from resident storage"
    );
}

// ---------------------------------------------------------------------------
// Test 4 (A.15): a NORMAL-reason exit to a non-trap process in a loop is a
// no-op -- the loop keeps yielding, it does NOT die.
//
// This pins the semantics boundary: only abnormal exits kill a non-trap
// process. A `normal`-reason exit signal is silently consumed (OTP
// `handle_exit_signal` trap_exit gate). The process must therefore keep
// yielding, not terminate.
// ---------------------------------------------------------------------------

#[test]
fn signal_drain_at_reduction_boundary_normal_exit_is_noop() {
    let mut sched = make_scheduler();
    let (module, func_idx) = spin_forever_module(&mut sched);

    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Yielded(ref p) if p == &pid),
        "loop must yield; got: {:?}",
        slot1
    );

    // Push a NORMAL-reason exit signal -- a no-op for a non-trap process.
    let from = dummy_sender_pid(996);
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_signal(Signal::Exit {
                from,
                reason: ExitReason::Normal,
                link_exit: false,
                // exit(OtherPid, normal) to a non-trapping process is a no-op
                // (NORMAL_KILLS is only set for the exit(self(), normal) quirk).
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("target must be resident");

    // The process must keep yielding, never dying.
    for _ in 0..4 {
        match sched.run_one() {
            RunResult::Yielded(ref p) if p == &pid => continue,
            other => panic!(
                "normal-reason exit must be a no-op; process must keep \
                 yielding, got: {:?}",
                other
            ),
        }
    }

    assert!(
        sched.test_contains_resident(&pid),
        "process must still be alive after a normal-reason exit signal"
    );
}

// ---------------------------------------------------------------------------
// System GC runs before its success notification.
//
// Scenario:
//   1. Spawn a "requester" process running `receive _ -> ok end` (parks when
//      empty mailbox).
//   2. Spawn a "target" process running `receive _ -> ok end` (parks too).
//   3. Run both once: both park (Waiting).
//   4. Inject a `Signal::SystemTask { request_id: 42, requester: requester_pid,
//      kind: GarbageCollect }` into the target's signal queue.
//   5. Wake the target via `wake_for_signal`.
//   6. Run the target one more slot: LoopRec drains the signal and yields.
//   7. The scheduler collects the target, records the collection, and only
//      then delivers `{garbage_collect, 42, true}`.
//
// OTP source: `erts_proc_sig_handle_rpc_call` in `erl_proc_sig_queue.c`
// delivers a reply to the requester after performing the requested task.
// ---------------------------------------------------------------------------

#[test]
fn system_task_signal_drain_delivers_reply_to_requester() {
    let mut sched = make_scheduler();

    // Build the shared receive-any module (used for both processes).
    let (module, func_idx) = receive_any_module(&mut sched);
    let _ok_idx = sched.atom_table().intern("ok").unwrap();

    // Spawn the requester: waits for a message.
    let requester_pid = sched.spawn_activated_module(
        module.clone(),
        EntryPoint {
            function: func_idx.clone(),
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Spawn the target: also waits for a message (so the signal lands on a
    // parked process that needs to be woken).
    let target_pid = sched.spawn_activated_module(
        module.clone(),
        EntryPoint {
            function: func_idx.clone(),
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Run both processes once to let them park at Wait.
    for _ in 0..2 {
        sched.run_one();
    }

    // Both must now be Waiting.
    assert!(
        matches!(
            sched.test_with_resident(&requester_pid, |process| process.status.clone()),
            Some(dreamvm_process::ProcessStatus::Waiting)
        ),
        "requester must be parked (Waiting) before signal injection"
    );
    assert!(
        matches!(
            sched.test_with_resident(&target_pid, |process| process.status.clone()),
            Some(dreamvm_process::ProcessStatus::Waiting)
        ),
        "target must be parked (Waiting) before signal injection"
    );

    // Inject a SystemTask signal into the target's queue.
    // RequestId = the integer 42 (easy to verify in the reply).
    let request_id = Term::int(42);
    let collections_before = sched.vm_registries().gc_accounting.totals().0;
    let requester_term_pid = requester_pid.clone();
    sched
        .test_with_resident_mut_preserving_membership(&target_pid, |process| {
            process.push_signal(Signal::SystemTask {
                request_id: request_id.clone(),
                requester: requester_term_pid,
                kind: SystemTaskKind::GarbageCollect {
                    mode: GcRequest::Major,
                },
            });
        })
        .expect("target must be resident");

    // Wake the target so it picks up the signal at its next LoopRec.
    sched.wake_for_signal(target_pid.clone());

    // Drive until the target finishes (its receive gets no message; the signal
    // drain delivers the reply to the requester but the target stays parked).
    // We just need the drain to run -- one slot is enough.
    // The target stays Waiting (no message for it); that is fine.
    sched.run_one();

    let collections_after = sched.vm_registries().gc_accounting.totals().0;
    assert_eq!(
        collections_after,
        collections_before + 1,
        "the target must be collected before success is observable"
    );

    // The requester must now have the OTP-shaped success notification.
    let (msg_count, all_msgs) = sched
        .test_with_resident(&requester_pid, |process| {
            (process.inbox.message_len(), process.inbox.peek_all())
        })
        .expect("requester must still be alive");
    assert_eq!(
        msg_count, 1,
        "requester must have exactly one pending GC result, got {msg_count}"
    );

    // Verify `{garbage_collect, 42, true}`.
    let reply = all_msgs.into_iter().next().unwrap();
    if let ReprView::Tuple(elems) = reply.view() {
        assert_eq!(elems.len(), 3, "reply tuple must have 3 elements");
        assert!(
            matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "garbage_collect"),
            "reply[0] must be the operation tag"
        );
        assert_eq!(
            elems[1],
            Term::int(42),
            "reply[1] must be the RequestId (42)"
        );
        assert!(
            matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "true"),
            "reply[2] must be true"
        );
    } else {
        panic!("reply must be a GC result tuple, got {reply:?}");
    }

    // Now wake the requester (it has a message) and run it to completion.
    sched.wake_for_signal(requester_pid.clone());
    let mut requester_exited = false;
    for _ in 0..10 {
        match sched.run_one() {
            RunResult::Exited(ref p, _, _) if p == &requester_pid => {
                requester_exited = true;
                break;
            }
            _ => continue,
        }
    }
    assert!(
        requester_exited,
        "requester must exit after receiving the GC result"
    );
}

#[test]
fn check_process_code_system_task_uses_target_owned_scan_and_tagged_reply() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(&mut sched);
    let requester_pid = sched.spawn_activated_module(
        module.clone(),
        EntryPoint {
            function: func_idx.clone(),
            args: vec![],
        },
        SpawnOpts::default(),
    );
    let target_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    sched.run_one();
    sched.run_one();

    let checked_module = sched
        .atom_table()
        .intern("module_without_old_generation")
        .unwrap();
    sched
        .test_with_resident_mut_preserving_membership(&target_pid, |process| {
            process.push_signal(Signal::SystemTask {
                request_id: Term::int(77),
                requester: requester_pid.clone(),
                kind: SystemTaskKind::CheckProcessCode {
                    module: checked_module,
                },
            });
        })
        .unwrap();
    sched.wake_for_signal(target_pid.clone());

    // First slot drains and yields; second owns the live frame scan and reply.
    sched.run_one();
    assert_eq!(
        sched
            .test_with_resident(&requester_pid, |process| process.inbox.message_len())
            .unwrap(),
        0,
        "a code-check result must not be acknowledged at signal drain"
    );
    sched.run_one();

    let messages = sched
        .test_with_resident(&requester_pid, |process| process.inbox.peek_all())
        .unwrap();
    assert_eq!(messages.len(), 1);
    let ReprView::Tuple(reply) = messages[0].view() else {
        panic!("code-check reply must be a tuple");
    };
    assert_eq!(reply.len(), 3);
    assert!(
        matches!(reply[0].view(), ReprView::Atom(a) if a.atom().as_str() == "check_process_code")
    );
    assert_eq!(reply[1], Term::int(77));
    assert!(matches!(reply[2].view(), ReprView::Atom(a) if a.atom().as_str() == "false"));
}

#[test]
fn taskless_process_serves_system_tasks_on_its_owner_scheduler() {
    let mut sched = make_scheduler();
    // The test-only resident admission creates the same lifecycle-only shape
    // as a runtime helper or Rust-side process: a live process record with no
    // interpreter Task.
    let requester = sched.test_admit_resident(SpawnOpts::default());
    let target = sched.test_admit_resident(SpawnOpts::default());

    let collections_before = sched.vm_registries().gc_accounting.totals().0;
    let checked_module = sched
        .atom_table()
        .intern("taskless_checked_module")
        .unwrap();
    let retained_message = Term::cons(
        Term::tuple2(Term::int(7), Term::int(8)),
        Term::cons(Term::int(9), Term::nil()),
    );
    sched
        .test_with_resident_mut_preserving_membership(&target, |process| {
            process.push_with_token(retained_message.clone(), None);
            process.push_signal(Signal::SystemTask {
                request_id: Term::int(101),
                requester: requester.clone(),
                kind: SystemTaskKind::GarbageCollect {
                    mode: GcRequest::Major,
                },
            });
            process.push_signal(Signal::SystemTask {
                request_id: Term::int(102),
                requester: requester.clone(),
                kind: SystemTaskKind::CheckProcessCode {
                    module: checked_module,
                },
            });
        })
        .unwrap();
    sched.wake_for_signal(target.clone());

    let _ = sched.run_one();

    assert_eq!(
        sched.vm_registries().gc_accounting.totals().0,
        collections_before + 1,
        "GC accounting must change before the success result is observable"
    );
    #[cfg(feature = "test-observability")]
    assert_eq!(
        sched.running_process_gc_root_observation(),
        Default::default(),
        "taskless GC must not be labeled as running-process collection"
    );
    assert_eq!(
        sched
            .test_with_resident(&target, |process| process.inbox.peek_all())
            .unwrap(),
        vec![retained_message],
        "task-less GC must retain and rewrite process-owned inbox roots"
    );
    let messages = sched
        .test_with_resident(&requester, |process| process.inbox.peek_all())
        .unwrap();
    assert_eq!(messages.len(), 2);
    assert_system_task_reply(&messages[0], "garbage_collect", 101, "true");
    assert_system_task_reply(&messages[1], "check_process_code", 102, "false");
}

#[test]
fn slot_local_signal_wake_serves_a_taskless_targets_system_task() {
    for (request_id, tag, payload, expected) in [
        (201, "garbage_collect", "major", "true"),
        (
            202,
            "check_process_code",
            "taskless_checked_module",
            "false",
        ),
    ] {
        let mut sched = make_scheduler();
        let target = sched.test_admit_resident(SpawnOpts::default());
        let (module, function) = request_system_task_module(&mut sched);
        let priority = sched.atom_table().intern("normal").expect("priority atom");
        let tag_atom = sched.atom_table().intern(tag).expect("request tag");
        let payload_atom = sched.atom_table().intern(payload).expect("request payload");
        let request = Term::tuple(vec![
            Term::atom_indexed(tag_atom),
            Term::int(request_id),
            Term::atom_indexed(payload_atom),
        ]);
        let requester = sched.spawn_activated_module(
            module,
            EntryPoint {
                function,
                args: vec![
                    Term::pid(target.clone()),
                    Term::atom_indexed(priority),
                    request,
                ],
            },
            SpawnOpts::default(),
        );

        let result = sched.run_one();
        assert!(
            matches!(
                result,
                RunResult::Waiting(ref pid) | RunResult::Yielded(ref pid)
                    if pid == &requester
            ),
            "the requester must remain live after issuing {tag}: {result:?}"
        );
        let messages = sched
            .test_with_resident(&requester, |process| process.inbox.peek_all())
            .expect("requester remains parked");
        assert_eq!(
            messages.len(),
            1,
            "the slot-local signal wake must serve {tag} before run_one returns"
        );
        assert_system_task_reply(&messages[0], tag, request_id, expected);
        assert_eq!(
            sched
                .test_with_resident(&target, |process| process.pending_signal_len())
                .expect("taskless target remains alive"),
            0,
            "the taskless target must drain the signal queued by {tag}"
        );
    }
}

#[test]
fn slot_local_signal_wake_keeps_pending_spawn_work_parked() {
    let mut sched = make_scheduler();
    let erlang = sched.atom_table().intern("erlang").expect("erlang atom");
    let node = sched.atom_table().intern("node").expect("node atom");
    let child = sched
        .test_admit_pending_beam(
            SpawnOpts::default(),
            SpawnIntent::Mfa {
                module: erlang,
                function: node,
                args: Vec::new(),
            },
        )
        .expect("pending BEAM child admission");
    let (module, function) = request_system_task_module(&mut sched);
    let priority = sched.atom_table().intern("normal").expect("priority atom");
    let request_tag = sched
        .atom_table()
        .intern("garbage_collect")
        .expect("request tag");
    let mode = sched.atom_table().intern("major").expect("GC mode");
    let requester = sched.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![
                Term::pid(child.clone()),
                Term::atom_indexed(priority),
                Term::tuple(vec![
                    Term::atom_indexed(request_tag),
                    Term::int(203),
                    Term::atom_indexed(mode),
                ]),
            ],
        },
        SpawnOpts::default(),
    );

    let first = sched.run_one();
    assert!(
        matches!(
            first,
            RunResult::Waiting(ref pid) | RunResult::Yielded(ref pid) if pid == &requester
        ),
        "the requester must remain live after issuing the system task: {first:?}"
    );
    let (child_status, pending_signals) = sched
        .test_with_resident(&child, |process| {
            (process.status.clone(), process.pending_signal_len())
        })
        .expect("spawn-intent activation keeps the child alive");
    assert_eq!(child_status, ProcessStatus::Runnable);
    assert_eq!(
        pending_signals, 1,
        "PendingSpawn must retain the system task for its installed interpreter task"
    );
    assert_eq!(
        sched
            .test_with_resident(&requester, |process| process.inbox.message_len())
            .expect("requester remains alive"),
        0,
        "PendingSpawn must not answer through the taskless fallback"
    );

    let second = sched.run_one();
    assert!(
        matches!(
            second,
            RunResult::Yielded(ref pid)
                | RunResult::Exited(ref pid, ExitReason::Normal, _)
                if pid == &child
        ),
        "the installed child task must run with its queued system task: {second:?}"
    );
    let replies = sched
        .test_with_resident(&requester, |process| process.inbox.peek_all())
        .expect("requester remains alive");
    assert_eq!(replies.len(), 1);
    assert_system_task_reply(&replies[0], "garbage_collect", 203, "true");
}

#[test]
fn taskless_exit_ahead_of_system_gc_fails_without_collecting() {
    let mut sched = make_scheduler();
    let requester = sched.test_admit_resident(SpawnOpts::default());
    let target = sched.test_admit_resident(SpawnOpts::default());
    let collections_before = sched.vm_registries().gc_accounting.totals().0;
    let shutdown = ExitReason::Abnormal(Term::atom(
        erly_symbols::Atom::from_utf8(b"shutdown").expect("static atom"),
    ));
    sched
        .test_with_resident_mut_preserving_membership(&target, |process| {
            process.push_signal(Signal::Exit {
                from: requester.clone(),
                reason: shutdown,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
            process.push_signal(Signal::SystemTask {
                request_id: Term::int(103),
                requester: requester.clone(),
                kind: SystemTaskKind::GarbageCollect {
                    mode: GcRequest::Major,
                },
            });
        })
        .unwrap();
    sched.wake_for_signal(target.clone());

    let _ = sched.run_one();

    assert!(!sched.test_contains_resident(&target));
    assert_eq!(
        sched.vm_registries().gc_accounting.totals().0,
        collections_before,
        "an older fatal exit must prevent the later GC task from running"
    );
    let messages = sched
        .test_with_resident(&requester, |process| process.inbox.peek_all())
        .unwrap();
    assert_eq!(messages.len(), 1);
    assert_system_task_reply(&messages[0], "garbage_collect", 103, "false");
}

fn assert_system_task_reply(message: &Term, tag: &str, id: i64, result: &str) {
    let ReprView::Tuple(reply) = message.view() else {
        panic!("system-task reply must be a tuple: {message:?}");
    };
    assert_eq!(reply.len(), 3);
    assert!(matches!(reply[0].view(), ReprView::Atom(a) if a.atom().as_str() == tag));
    assert_eq!(reply[1], Term::int(id));
    assert!(matches!(reply[2].view(), ReprView::Atom(a) if a.atom().as_str() == result));
}

// ---------------------------------------------------------------------------
// A completed system task drops its reply when the requester has died.
//
// The target must still perform the work, but delivering its result to a pid
// that is no longer live is an ordinary dropped send. The dead-target contract
// is covered separately at the request-system-task BIF boundary.
// ---------------------------------------------------------------------------

#[test]
fn system_task_reply_to_dead_requester_is_dropped() {
    let mut sched = make_scheduler();

    // Spawn a requester that waits for a message.
    let (module, func_idx) = receive_any_module(&mut sched);
    let requester_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Park the requester.
    sched.run_one();

    // Manually push a SystemTask onto the target's queue with a requester pid
    // that no longer exists.
    let dead_node: Atom = "nonode@nohost".parse().expect("valid node atom");
    let dead_erl = erly_symbols::Pid::new(dead_node, 9999, 0, 0);
    let dead_requester = Pid::external(dead_erl);

    sched
        .test_with_resident_mut_preserving_membership(&requester_pid, |process| {
            process.push_signal(Signal::SystemTask {
                request_id: Term::int(99),
                requester: dead_requester,
                kind: SystemTaskKind::GarbageCollect {
                    mode: GcRequest::Major,
                },
            });
        })
        .expect("requester must be resident");

    // Wake the requester so it drains the signal at LoopRec.
    sched.wake_for_signal(requester_pid.clone());

    // Run the target. It drains the request, collects, and drops the reply when
    // delivery finds that the requester is gone. The target then parks again.
    sched.run_one();

    // The requester's mailbox must remain empty (no self-delivery).
    assert_eq!(
        sched
            .test_with_resident(&requester_pid, |process| process.inbox.message_len())
            .expect("requester still alive"),
        0,
        "dead-requester system task must not put any message in the requester's mailbox"
    );
}

// ---------------------------------------------------------------------------
// Test 6 (BL-STDLIB-01): `kill` reason bypasses trap_exit.
//
// Scenario:
//   1. Spawn a process running `receive _ -> ok end` with trap_exit = true.
//   2. Run one slot: process parks (Waiting).
//   3. Push Signal::Exit { reason: ExitReason::Kill, link_exit: false }.
//      ExitReason::Kill maps from the atom `kill`; the scheduler's drain
//      must NOT convert this to a mailbox message even though trap_exit = true.
//   4. Call wake_for_signal.
//   5. Run one more slot: LoopRec drains the Kill signal; despite trap_exit,
//      the process dies with reason `killed` (OTP maps Kill -> killed at the
//      exception-raise site).
//
// OTP: `handle_exit_signal` in `erl_proc_sig_queue.c:4633` -- the Kill branch
// at line 4741 is taken BEFORE the `trap_exit` check at line 4741 so that
// `kill` is untrappable.  The exit reason in the resulting exception is `killed`
// (the atom), not `kill`.
// OTP `bif.c` `exit_2` line 1862; `erl_proc_sig_queue.c` `am_kill` handling.
// ---------------------------------------------------------------------------

#[test]
fn signal_drain_kill_bypasses_trap_exit() {
    let mut sched = make_scheduler();
    let (module, func_idx) = receive_any_module(&mut sched);

    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Enable trap_exit -- the Kill signal must bypass it.
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.flags.trap_exit = true;
        })
        .expect("target must be resident");

    // Slot 1: process parks -- trap_exit does not prevent parking.
    let slot1 = sched.run_one();
    assert!(
        matches!(slot1, RunResult::Waiting(ref p) if p == &pid),
        "trap_exit process must park on empty receive; got: {:?}",
        slot1
    );

    // Push a Kill exit signal: reason `kill` atom -> ExitReason::Kill.
    let from = dummy_sender_pid(994);
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_signal(Signal::Exit {
                from,
                reason: ExitReason::Kill,
                link_exit: false,
                normal_kills: false,
                trace_token: None,
                priority: false,
            });
        })
        .expect("target must be resident");

    sched.wake_for_signal(pid.clone());

    // Slot 2: LoopRec drains the Kill signal; despite trap_exit = true,
    // the process must die.  OTP maps ExitReason::Kill -> reason `killed`
    // at the exception site.
    let slot2 = sched.run_one();
    match slot2 {
        RunResult::Exception(ref p, InterpError::Exception(ref exc)) if p == &pid => {
            // OTP maps kill -> killed at the raise site
            // (`erl_proc_sig_queue.c` `erts_proc_exit_reason_is_kill_like`
            // + `EXIT_REASON_KILL_DEFAULT_HANDLING` -> reason becomes `killed`).
            let killed_idx = sched.atom_table().intern("killed").expect("intern");
            assert_eq!(
                exc.value,
                Term::atom_indexed(killed_idx),
                "kill exit reason must become `killed` in the exception, got {:?}",
                exc.value
            );
        }
        other => panic!("trap_exit process must still die on a Kill signal; got: {other:?}"),
    }

    assert!(
        !sched.test_contains_resident(&pid),
        "kill-signalled process must be removed from resident storage"
    );
}
