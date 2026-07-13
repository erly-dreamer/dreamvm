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
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, Operand, Register};
use dreamvm_process::{ExitReason, ProcessStatus, Signal, SpawnOpts, SystemTaskKind};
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
fn receive_any_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
    let mod_name = atom_table.intern("recv_test").expect("intern");
    let func_name = atom_table.intern("run").expect("intern");
    let ok_idx = atom_table.intern("ok").expect("intern");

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
            src: Operand::Literal(dreamvm_term::OffHeapTerm::detach(&Term::atom_indexed(
                ok_idx.clone(),
            ))),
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
        mod_name,
        vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );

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
fn spin_forever_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
    let mod_name = atom_table.intern("spin_test").expect("intern");
    let func_name = atom_table.intern("run").expect("intern");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Jump { label: Label(1) },
    ];

    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }

    let module = DreamModule::with_defaults(
        mod_name,
        vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );

    (module, func_name)
}

/// Make a fresh `ErlPid` from the nonode@nohost atom for use as a signal sender.
fn dummy_sender_pid(n: u32) -> dreamvm_term::Pid {
    let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
    let erl_pid = erly_symbols::Pid::new(node, n, 0, 0);
    dreamvm_term::Pid::new(erl_pid)
}

/// Build a scheduler with default atom table and BIF table.
fn make_scheduler() -> Scheduler {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    Scheduler::new(atom_table, bif_table)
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
    let (module, func_idx) = receive_any_module(sched.atom_table());

    let pid = sched.spawn(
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
        sched.process_table().get(&pid).unwrap().status,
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
        .process_table_mut()
        .get_mut(&pid)
        .expect("target must be in table")
        .push_signal(Signal::Exit {
            from,
            reason: die_reason,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });

    // Re-enqueue the parked process as if the signal wakeup path fired.
    // In production this is driven by signal_wakeups from ProcessBifCtx;
    // here we call wake_for_signal directly per Scheduler's public API.
    sched.wake_for_signal(pid.clone());

    assert_eq!(
        sched.process_table().get(&pid).unwrap().status,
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
        !sched.process_table().contains(&pid),
        "exited process must be removed from the process table"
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
    let (module, func_idx) = receive_any_module(sched.atom_table());

    let pid = sched.spawn(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Enable trap_exit before the first slot.
    sched
        .process_table_mut()
        .get_mut(&pid)
        .expect("target must be in table")
        .flags
        .trap_exit = true;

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
        .process_table_mut()
        .get_mut(&pid)
        .expect("target must be in table")
        .push_signal(Signal::Exit {
            from,
            reason: die_reason,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });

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
        !sched.process_table().contains(&pid),
        "normally-exited process must be removed from the process table"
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
    let (module, func_idx) = spin_forever_module(sched.atom_table());

    let pid = sched.spawn(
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
        .process_table_mut()
        .get_mut(&pid)
        .expect("target must be in table")
        .push_signal(Signal::Exit {
            from,
            reason: die_reason,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });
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
        !sched.process_table().contains(&pid),
        "exited process must be removed from the process table"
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
    let (module, func_idx) = spin_forever_module(sched.atom_table());

    let pid = sched.spawn(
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
        .process_table_mut()
        .get_mut(&pid)
        .expect("target must be in table")
        .push_signal(Signal::Exit {
            from,
            reason: ExitReason::Normal,
            link_exit: false,
            // exit(OtherPid, normal) to a non-trapping process is a no-op
            // (NORMAL_KILLS is only set for the exit(self(), normal) quirk).
            normal_kills: false,
            trace_token: None,
            priority: false,
        });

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
        sched.process_table().contains(&pid),
        "process must still be alive after a normal-reason exit signal"
    );
}

// ---------------------------------------------------------------------------
// Test 5 (task #116): Signal::SystemTask drain delivers {RequestId, ok} to
// the requester's mailbox.
//
// Scenario:
//   1. Spawn a "requester" process running `receive _ -> ok end` (parks when
//      empty mailbox).
//   2. Spawn a "target" process running `receive _ -> ok end` (parks too).
//   3. Run both once: both park (Waiting).
//   4. Inject a `Signal::SystemTask { request_id: 42, requester: requester_pid,
//      kind: GarbageCollect }` into the target's signal queue.
//   5. Wake the target via `wake_for_signal`.
//   6. Run the target one more slot: LoopRec drains the SystemTask signal,
//      delivers {42, ok} to the requester's mailbox, and wakes the requester.
//   7. Run the requester: it matches the {42, ok} message and exits normally.
//
// OTP source: `erts_proc_sig_handle_rpc_call` in `erl_proc_sig_queue.c`
// delivers a reply to the requester after performing the requested task.
// DREAM stubs the task body to `ok` at v0.6; the reply delivery path is real.
// ---------------------------------------------------------------------------

#[test]
fn system_task_signal_drain_delivers_reply_to_requester() {
    let mut sched = make_scheduler();

    // Build the shared receive-any module (used for both processes).
    let (module, func_idx) = receive_any_module(sched.atom_table());
    let _ok_idx = sched.atom_table().intern("ok").unwrap();

    // Spawn the requester: waits for a message.
    let requester_pid = sched.spawn(
        module.clone(),
        EntryPoint {
            function: func_idx.clone(),
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Spawn the target: also waits for a message (so the signal lands on a
    // parked process that needs to be woken).
    let target_pid = sched.spawn(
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
            sched.process_table().get(&requester_pid).map(|p| &p.status),
            Some(dreamvm_process::ProcessStatus::Waiting)
        ),
        "requester must be parked (Waiting) before signal injection"
    );
    assert!(
        matches!(
            sched.process_table().get(&target_pid).map(|p| &p.status),
            Some(dreamvm_process::ProcessStatus::Waiting)
        ),
        "target must be parked (Waiting) before signal injection"
    );

    // Inject a SystemTask signal into the target's queue.
    // RequestId = the integer 42 (easy to verify in the reply).
    let request_id = Term::int(42);
    let requester_term_pid = Pid::new(requester_pid.clone());
    sched
        .process_table_mut()
        .get_mut(&target_pid)
        .expect("target must be in table")
        .push_signal(Signal::SystemTask {
            request_id: request_id.clone(),
            requester: requester_term_pid,
            kind: SystemTaskKind::GarbageCollect,
        });

    // Wake the target so it picks up the signal at its next LoopRec.
    sched.wake_for_signal(target_pid.clone());

    // Drive until the target finishes (its receive gets no message; the signal
    // drain delivers the reply to the requester but the target stays parked).
    // We just need the drain to run -- one slot is enough.
    // The target stays Waiting (no message for it); that is fine.
    sched.run_one();

    // The requester must now have {42, ok} in its mailbox (delivered by the
    // signal drain on the target's LoopRec iteration).
    let requester_proc = sched
        .process_table()
        .get(&requester_pid)
        .expect("requester must still be alive");

    let msg_count = requester_proc.inbox.message_len();
    assert_eq!(
        msg_count, 1,
        "requester must have exactly one pending message ({{42, ok}}), got {msg_count}"
    );

    // Verify the shape of the reply: must be {42, ok}.
    let all_msgs = requester_proc.inbox.peek_all();
    let reply = all_msgs.into_iter().next().unwrap();
    if let ReprView::Tuple(elems) = reply.view() {
        assert_eq!(elems.len(), 2, "reply tuple must have 2 elements");
        assert_eq!(
            elems[0],
            Term::int(42),
            "reply[0] must be the RequestId (42)"
        );
        assert!(
            matches!(elems[1].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
            "reply[1] must be the atom `ok`"
        );
    } else {
        panic!("reply must be a 2-tuple {{RequestId, ok}}, got {reply:?}");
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
        "requester must exit after receiving the {{RequestId, ok}} reply"
    );
}

// ---------------------------------------------------------------------------
// Test 6 (task #116): System task to a dead target is a no-op.
//
// Validates the dead-pid path: injecting a SystemTask signal onto a process
// that is no longer in the table (simulating what would happen if the target
// died between BIF call and signal delivery) does not crash and leaves the
// requester mailbox empty.
//
// This test directly injects a SystemTask into the requester's OWN signal
// queue with a dead target pid as the `requester` field (which is ignored by
// the drain since it's the one receiving the task).  A simpler proxy: spawn
// a target, let it exit, then push a task targeted at the dead pid -- but
// since ProcessTable::get_mut returns None for a dead target, the BIF body
// itself is a no-op.  We verify this by checking the requester mailbox stays
// empty after running.
// ---------------------------------------------------------------------------

#[test]
fn system_task_dead_target_produces_no_reply() {
    let mut sched = make_scheduler();

    // Spawn a requester that waits for a message.
    let (module, func_idx) = receive_any_module(sched.atom_table());
    let requester_pid = sched.spawn(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Park the requester.
    sched.run_one();

    // Manually push a SystemTask onto the requester's own queue where the
    // *requester* field points to a dead pid that no longer exists.  When
    // drained, `ctx.table.get_mut(&requester_erl)` returns None and the
    // delivery is silently skipped -- no message lands anywhere.
    let dead_node: Atom = "nonode@nohost".parse().expect("valid node atom");
    let dead_erl = erly_symbols::Pid::new(dead_node, 9999, 0, 0);
    let dead_requester = Pid::new(dead_erl);

    sched
        .process_table_mut()
        .get_mut(&requester_pid)
        .expect("requester must be in table")
        .push_signal(Signal::SystemTask {
            request_id: Term::int(99),
            requester: dead_requester,
            kind: SystemTaskKind::GarbageCollect,
        });

    // Wake the requester so it drains the signal at LoopRec.
    sched.wake_for_signal(requester_pid.clone());

    // Run the requester: it drains the SystemTask and tries to deliver the
    // reply to the dead requester -- delivery is silently skipped.  The
    // requester itself has no message, so it parks again.
    sched.run_one();

    // The requester's mailbox must remain empty (no self-delivery).
    let req_proc = sched
        .process_table()
        .get(&requester_pid)
        .expect("requester still alive");
    assert_eq!(
        req_proc.inbox.message_len(),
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
    let (module, func_idx) = receive_any_module(sched.atom_table());

    let pid = sched.spawn(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Enable trap_exit -- the Kill signal must bypass it.
    sched
        .process_table_mut()
        .get_mut(&pid)
        .expect("target must be in table")
        .flags
        .trap_exit = true;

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
        .process_table_mut()
        .get_mut(&pid)
        .expect("target must be in table")
        .push_signal(Signal::Exit {
            from,
            reason: ExitReason::Kill,
            link_exit: false,
            normal_kills: false,
            trace_token: None,
            priority: false,
        });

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
        !sched.process_table().contains(&pid),
        "kill-signalled process must be removed from the process table"
    );
}
