//! M5 integration tests for the additive `max_signal_queue_len` off-heap
//! (in-transit) signal-queue cap.
//!
//! # What these tests cover
//!
//! The DREAM-only hard cap on a process's typed signal queue
//! (`Process::signal_queue` -- the Exit / Down / Monitor / Link / Unlink
//! signals that have arrived but not yet been folded into the mailbox). It is
//! the sibling of the M3 `max_message_queue_len` mailbox cap, for the OUTER
//! (signal) queue instead of the INNER (message) queue.
//!
//! OTP places NO length bound on the in-transit signal queue (`sig_inq` is an
//! unbounded linked list; `erl_message.h`'s `ErtsSignalInQueue` carries no
//! length field, and `erl_proc_sig_queue.c` never rejects an enqueue), so there
//! is no differential oracle for the cap-ARMED behaviour -- it is an additive
//! DREAM correctness bound. The *additive* guarantee is proven by the cap-OFF
//! path: with the default (cap off) the exact same flood drains normally and
//! the process survives, exactly like C BEAM.
//!
//! These tests drive the real resident-store and scheduler signal path: a
//! process is spawned, parked in a receive, then flooded through a scoped
//! process projection via `Process::push_signal` (the same process-local
//! funnel every signal-producing BIF uses) and run through
//! `Scheduler::run_one`. No mock.
//!
//! # Enforcement point
//!
//! The cap is checked at SLOT ENTRY, before the dispatcher drains the queue.
//! The dispatcher drains the whole signal queue every slot (at LoopRec and at
//! the reduction-yield boundary, `drain_signals` in dreamvm-interp), so the
//! peak in-transit backlog is observable only at slot entry -- the moment the
//! memory pressure is real. See `dreamvm-sched`'s `run_one` M5 block.

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, ModuleValue, Operand, PortableModuleAtomImage,
    Register,
};
use dreamvm_process::{ProcessStatus, Signal, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Pid as DreamPid, ReprView, Term};
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Test helpers
// ---------------------------------------------------------------------------

/// Build a `DreamModule` that enters a receive, accepts any message, returns
/// `ok`, and otherwise parks. Identical shape to the `signal_drain` harness.
///
/// ```text
/// Label(1)  LoopRec { fail: Label(2), dst: X(0) }
///           RemoveMessage
///           Move { src: Atom(ok), dst: X(0) }
///           Return
/// Label(2)  Wait { start: Label(1) }
/// ```
fn receive_any_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
    let canonical =
        ["sigcap_recv", "run", "ok"].map(|name| name.parse::<Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [module_atom, function_atom, ok_atom] = &canonical;
    let mod_name = atom_image.locus_of(module_atom).expect("module locus");
    let func_locus = atom_image.locus_of(function_atom).expect("function locus");
    let ok_idx = atom_image.locus_of(ok_atom).expect("ok locus");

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

/// A distinct `Pid` from the nonode@nohost node, for use as a signal sender.
fn sender_pid(n: u32) -> dreamvm_term::Pid {
    let node = "nonode@nohost".parse::<Atom>().expect("valid atom");
    dreamvm_term::Pid::external(erly_symbols::Pid::new(node, n, 0, 0))
}

fn make_scheduler() -> Scheduler {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    Scheduler::new(atom_table, bif_table)
}

/// Spawn a parked receive-any process and return its pid. After this call the
/// process status is `Waiting` (it ran one slot, found no message, parked).
fn spawn_parked(sched: &mut Scheduler) -> DreamPid {
    let (module, func_idx) = receive_any_module(sched.atom_table());
    let module = sched
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate parked receiver module");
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
        matches!(slot1, RunResult::Waiting(ref p) if p == &pid),
        "process must park on empty receive; got {slot1:?}"
    );
    pid
}

/// Push `count` benign `Signal::Link` signals into the target's signal queue.
/// `Link` is the simplest signal that is unconditionally retained until drained
/// (it always inserts into the links set; nothing discards it on subscription
/// state), so it cleanly grows the in-transit queue.
fn flood_link_signals(sched: &mut Scheduler, pid: &DreamPid, count: u32) {
    sched
        .test_with_resident_mut_preserving_membership(pid, |process| {
            for i in 0..count {
                process.push_signal(Signal::Link {
                    from: sender_pid(1000 + i),
                });
            }
        })
        .expect("target must be resident");
}

/// Assert the result is a 2-tuple `{Atom, Int}` and return `(atom_name, int)`.
fn expect_tagged_int(result: &Term) -> (String, i64) {
    match result.view() {
        ReprView::Tuple(elems) if elems.len() == 2 => {
            let tag = match elems[0].view() {
                ReprView::Atom(a) => a.atom().as_str().to_string(),
                other => panic!("expected atom tag, got {other:?}"),
            };
            let n = match elems[1].view() {
                ReprView::Int(n) => n,
                other => panic!("expected int, got {other:?}"),
            };
            (tag, n)
        }
        other => panic!("expected 2-tuple result, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Test 1: cap ARMED -> the flooded process is killed with a typed reason.
// ---------------------------------------------------------------------------

#[test]
fn signal_queue_cap_breach_kills_with_typed_reason() {
    let mut sched = make_scheduler();
    sched.set_max_signal_queue_len(10).unwrap();
    assert_eq!(sched.max_signal_queue_len(), 10, "cap wired through");

    let pid = spawn_parked(&mut sched);

    // Flood 40 signals into a 10-armed queue and wake the target so it gets a
    // slot. The slot-entry M5 check sees the 40-deep backlog and kills.
    flood_link_signals(&mut sched, &pid, 40);
    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.inbox.signal_len())
            .unwrap(),
        40,
        "flood must have grown the in-transit signal queue to 40"
    );
    sched.wake_for_signal(pid.clone());

    let slot = sched.run_one();
    match slot {
        RunResult::Exited(ref p, dreamvm_process::ExitReason::Abnormal(ref reason), _)
            if p == &pid =>
        {
            let (tag, n) = expect_tagged_int(reason);
            assert_eq!(
                tag, "signal_queue_overflow",
                "the kill reason must name the signal-queue bound"
            );
            assert_eq!(n, 10, "the reason tuple carries the configured cap N");
        }
        other => panic!(
            "flooded process must be terminated with {{signal_queue_overflow, N}}; got {other:?}"
        ),
    }

    assert!(
        !sched.test_contains_resident(&pid),
        "the overflowed process must be removed from resident storage"
    );
}

// ---------------------------------------------------------------------------
// Test 2: cap OFF (the additive proof) -> the SAME flood drains; no kill.
// ---------------------------------------------------------------------------

#[test]
fn signal_queue_cap_off_is_byte_for_byte_c_beam() {
    let mut sched = make_scheduler();
    assert_eq!(sched.max_signal_queue_len(), 0, "cap defaults OFF");

    let pid = spawn_parked(&mut sched);

    // The same 40-signal flood. With the cap off the process drains every
    // signal at LoopRec and parks again -- it is NOT killed. This is exactly C
    // BEAM behaviour: an unbounded in-transit queue that the receiver drains.
    flood_link_signals(&mut sched, &pid, 40);
    sched.wake_for_signal(pid.clone());

    let slot = sched.run_one();
    assert!(
        matches!(slot, RunResult::Waiting(ref p) if p == &pid),
        "with the cap off the flooded process must drain and re-park, not die; got {slot:?}"
    );

    let (signal_len, links) = sched
        .test_with_resident(&pid, |process| {
            (
                process.inbox.signal_len(),
                process.rare_opt().map_or(0, |rare| rare.links.len()),
            )
        })
        .expect("process must still be alive with the cap off");
    assert_eq!(
        signal_len, 0,
        "every flooded signal must have drained (no drop, no kill)"
    );
    // The 40 Link signals all inserted into the links set -- proof the signals
    // were genuinely processed, not silently discarded.
    assert_eq!(
        links, 40,
        "all 40 Link signals must have been applied to the links set"
    );
}

// ---------------------------------------------------------------------------
// Test 3: cap ARMED but the queue kept under it -> semantics untouched.
// ---------------------------------------------------------------------------

#[test]
fn signal_queue_cap_below_threshold_drains_normally() {
    let mut sched = make_scheduler();
    sched.set_max_signal_queue_len(50).unwrap();

    let pid = spawn_parked(&mut sched);

    // 11 signals, well under the cap of 50: the process must drain them all and
    // survive, proving the cap is a backstop and does not perturb below-cap
    // delivery.
    flood_link_signals(&mut sched, &pid, 11);
    sched.wake_for_signal(pid.clone());

    let slot = sched.run_one();
    assert!(
        matches!(slot, RunResult::Waiting(ref p) if p == &pid),
        "an under-cap signal burst must drain and re-park; got {slot:?}"
    );

    let (signal_len, links) = sched
        .test_with_resident(&pid, |process| {
            (
                process.inbox.signal_len(),
                process.rare_opt().map_or(0, |rare| rare.links.len()),
            )
        })
        .expect("under-cap process must survive");
    assert_eq!(signal_len, 0, "under-cap signals must drain");
    assert_eq!(links, 11, "all 11 under-cap signals applied");
}

// ---------------------------------------------------------------------------
// Test 4: the two caps COMPOSE -- exactly at the cap boundary fires (>= N).
// ---------------------------------------------------------------------------

#[test]
fn signal_queue_cap_fires_exactly_at_boundary() {
    // The cap is an inclusive `>= N` bound (matching M3's mailbox cap). Arm at
    // N, flood EXACTLY N, and assert the kill fires -- the boundary case the
    // `>=` (not `>`) comparison pins.
    let mut sched = make_scheduler();
    sched.set_max_signal_queue_len(16).unwrap();

    let pid = spawn_parked(&mut sched);
    flood_link_signals(&mut sched, &pid, 16);
    sched.wake_for_signal(pid.clone());

    let slot = sched.run_one();
    match slot {
        RunResult::Exited(ref p, dreamvm_process::ExitReason::Abnormal(ref reason), _)
            if p == &pid =>
        {
            let (tag, n) = expect_tagged_int(reason);
            assert_eq!(tag, "signal_queue_overflow");
            assert_eq!(n, 16, "cap N carried in the reason");
        }
        other => panic!("a queue length == cap must trip the bound; got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Test 5: one-under-cap survives (the exclusive lower edge of the `>=` bound).
// ---------------------------------------------------------------------------

#[test]
fn signal_queue_cap_one_under_boundary_survives() {
    let mut sched = make_scheduler();
    sched.set_max_signal_queue_len(16).unwrap();

    let pid = spawn_parked(&mut sched);
    // 15 = cap - 1: must NOT trip; the process drains and survives.
    flood_link_signals(&mut sched, &pid, 15);
    sched.wake_for_signal(pid.clone());

    let slot = sched.run_one();
    assert!(
        matches!(slot, RunResult::Waiting(ref p) if p == &pid),
        "a queue length of cap-1 must survive; got {slot:?}"
    );
    assert!(
        sched.test_contains_resident(&pid),
        "the under-boundary process must remain alive"
    );
    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Waiting,
        "the survivor must have drained and re-parked"
    );
}
