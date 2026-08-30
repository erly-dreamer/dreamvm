//! Arrival-order ordering between a deferred link-EXIT signal and a plain
//! message for a NON-PARKED (Runnable/Running) target.
//!
//! # The invariant under test
//!
//! OTP keeps signals (link-EXIT, monitor-DOWN, ...) and ordinary messages in
//! ONE arrival-ordered queue (`erl_proc_sig_queue.c`). When a non-message
//! signal is folded into the message queue at the receiver's next receive, it
//! is spliced in AT ITS ARRIVAL POSITION -- not appended to the tail
//! (`convert_to_msg`: `*next_sig = msg` replaces the signal in place; the
//! converted message inherits the signal's slot, and `mlenoffs` carries the
//! count of messages that arrived after it). So a link-EXIT that ARRIVES
//! before a later message is processed BEFORE that message.
//!
//! DREAM splits the inbound queue: plain messages land straight in the
//! `Mailbox`, but typed signals sit in a separate per-process `SignalQueue`
//! and are converted to a mailbox message only at the receiver's next
//! `LoopRec` (`drain_signals`), where the converted message is APPENDED TO THE
//! MAILBOX TAIL (`Process::push_with_token`). So a link-EXIT that arrives
//! before a later message, but is drained after that message is already in the
//! mailbox, is processed OUT of causal order: the later message is seen first.
//!
//! # Why NON-PARKED specifically
//!
//! The realistic consumer-facing case -- a parked (`Waiting`) trapping target
//! (idle gen_servers / supervisors) -- is already fixed: `exit_process`
//! converts a parked trapper's link-EXIT to a mailbox message in causal order
//! at exit time (`dreamvm-process` `table.rs`, the `status == Waiting &&
//! trap_exit` branch). The residual is the NON-PARKED (Runnable/Running)
//! target, which still takes `exit_process`'s deferred `push_signal` path and
//! drains the EXIT to the tail at its own next `LoopRec`.
//!
//! # The repro (run-queue order `[W, S, T]`)
//!
//! 1. T traps exits and is linked to W. T is Runnable but has NOT yet run
//!    (so it is non-parked when W dies; the parked-case fix does not fire).
//! 2. W exits abnormally -> a link-EXIT signal lands in T's signal queue
//!    while T is Runnable (`exit_process` deferred path).
//! 3. S then sends T a plain message M (lands behind the EXIT in the inbox).
//! 4. T runs: at `LoopRec` the drain folds the EXIT into the message queue at
//!    its arrival slot (ahead of M), then matches the head -> sees the EXIT.
//!
//! OTP order: `{'EXIT', W, crashed}` then M. DREAM now matches; before the fix
//! DREAM tail-appended the converted EXIT and saw M first (the pinned bug).
//!
//! # Status: GREEN (fixed)
//!
//! The structural fix landed: messages and signals share one arrival-ordered
//! [`dreamvm_process::Inbox`] (chunk 1), and the receive-time `drain_signals`
//! folds a converted Exit/DOWN signal into the message queue AT ITS ARRIVAL
//! SLOT instead of the tail (chunk 2), matching OTP `convert_to_msg`. See
//! `docs/design/otp-surface/signal-message-arrival-ordering.md`. This test was committed
//! RED first and pins the invariant against regression.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, FunctionIr, Instruction, Label, Register};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

/// Build a `DreamModule` that receives exactly one message and RETURNS it
/// (so the scheduler's `Exited(_, _, value)` carries the first message the
/// process actually consumed).
///
/// ```text
/// Label(1)
///   LoopRec { fail: Label(2), dst: X(0) }   <- peek; X(0) <- matched message
///   RemoveMessage                            <- consume it
///   Return                                   <- return X(0) (the message)
/// Label(2)
///   Wait { start: Label(1) }                 <- park if mailbox empty
/// ```
fn receive_return_module(atom_table: &AtomTable) -> (DreamModule, dreamvm_term::AtomIndex) {
    let module_atom: erly_symbols::Atom = "recv_return".parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "run".parse().expect("function atom");
    let atom_image =
        dreamvm_ir::PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
            .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let func_locus = atom_image.locus_of(&function_atom).expect("function locus");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::RemoveMessage,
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
            name: func_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );

    (module, atom_table.intern("run").expect("entry atom"))
}

// ---------------------------------------------------------------------------
// Non-parked target: deferred link-EXIT must be seen BEFORE a later message.
// ---------------------------------------------------------------------------
#[test]
fn nonparked_link_exit_before_later_message() {
    let mut sched = make_scheduler();
    let (t_module, run_idx) = receive_return_module(sched.atom_table());
    let (w_module, _) = receive_return_module(sched.atom_table());

    // T: the trapping target. Spawned FIRST so it is the run-queue head, but
    // NOT run yet -- it must be non-parked (Runnable) when W dies.
    let t_module = sched
        .activate_portable_module(std::sync::Arc::new(t_module))
        .expect("activate trapping target module");
    let t = sched.spawn_activated_module(
        t_module,
        EntryPoint {
            function: run_idx.clone(),
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // W: the linked process that will die.
    let w_module = sched
        .activate_portable_module(std::sync::Arc::new(w_module))
        .expect("activate linked worker module");
    let w = sched.spawn_activated_module(
        w_module,
        EntryPoint {
            function: run_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // T traps exits, is linked to W, and is explicitly Runnable (non-parked).
    sched
        .test_with_resident_mut_preserving_membership(&t, |process| {
            process.flags.trap_exit = true;
        })
        .expect("T is resident");
    assert!(sched.test_with_resident_ops(|residents| residents.link(&t, &w)));

    // Step 1 (W exits): the link-EXIT lands in T's signal queue. Because T is
    // Runnable (not Waiting), exit_process takes the DEFERRED push_signal path
    // -- the residual bug's code path -- rather than the parked-case fix.
    let crashed = {
        let idx = sched.atom_table().intern("crashed").expect("intern");
        ExitReason::Abnormal(Term::atom_indexed(idx))
    };
    sched.terminate_process(&w, crashed);

    // Step 2 (S sends T a message): M arrives in T's mailbox AFTER the EXIT.
    let late_idx = sched.atom_table().intern("late_msg").expect("intern");
    assert!(sched.test_with_resident_ops(|residents| {
        residents.send(&t, Term::atom_indexed(late_idx.clone()))
    }));

    // Step 3 (T runs): the drain folds the EXIT into the message queue at its
    // arrival slot (ahead of M), then matches the head. The first message T
    // consumes is the Exited return value.
    let first = run_until_exit(&mut sched, &t);

    // OTP: the link-EXIT arrived first, so the first message is
    // `{'EXIT', W, crashed}` -- and DREAM now matches (it returned `late_msg`
    // before the fix).
    match first.view() {
        ReprView::Tuple(elems) if elems.len() == 3 => match elems[0].view() {
            ReprView::Atom(a) => assert_eq!(
                a.atom().as_str(),
                "EXIT",
                "first message must be the link-EXIT tuple (arrival order), \
                 not the later `late_msg`; got first element {:?}",
                elems[0]
            ),
            other => panic!("expected EXIT atom as tuple head, got {other:?}"),
        },
        other => panic!(
            "first message must be `{{'EXIT', W, crashed}}` (the earlier-arriving \
             signal), but DREAM delivered the later message first: {other:?}"
        ),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_scheduler() -> Scheduler {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    Scheduler::new(atom_table, bif_table)
}

/// Run slots until `pid` exits; return its `X[0]` return value.
fn run_until_exit(sched: &mut Scheduler, pid: &dreamvm_term::Pid) -> Term {
    for _ in 0..64 {
        match sched.run_one() {
            RunResult::Exited(ref p, _, ref value) if p == pid => return value.clone(),
            RunResult::Drained => panic!("scheduler drained before {pid:?} exited"),
            _ => {}
        }
    }
    panic!("{pid:?} did not exit within the slot budget");
}
