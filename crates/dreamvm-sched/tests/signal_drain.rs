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

use std::collections::HashMap;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, Operand, Register};
use dreamvm_process::{ExitReason, ProcessStatus, Signal, SpawnOpts};
use dreamvm_sched::{EntryPoint, InterpError, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Repr, Term};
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
            src: Operand::Literal(Term(Repr::Atom(ok_idx.clone()))),
            dst: Register::X(0),
        },
        Instruction::Return,
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];

    let mut label_offsets = HashMap::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }

    let module = DreamModule {
        name: mod_name,
        functions: vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
        metadata: ::dreamvm_ir::ModuleMetadata::default(),
    };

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

    let mut label_offsets = HashMap::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }

    let module = DreamModule {
        name: mod_name,
        functions: vec![FunctionIr {
            name: func_name.clone(),
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
        metadata: ::dreamvm_ir::ModuleMetadata::default(),
    };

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
        ExitReason::Abnormal(Term(Repr::Atom(die_idx)))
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
                Term(Repr::Atom(die_idx)),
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
        ExitReason::Abnormal(Term(Repr::Atom(die_idx)))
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
        ExitReason::Abnormal(Term(Repr::Atom(die_idx)))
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
