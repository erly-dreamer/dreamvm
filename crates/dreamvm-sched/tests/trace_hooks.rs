//! Integration tests for Chain B trace event hooks beyond `call`.
//!
//! # What these tests cover
//!
//! Each test enables one specific trace flag on a process, runs the
//! corresponding code path, then asserts that the tracer process's mailbox
//! received the expected trace message.
//!
//! Event classes tested:
//!
//! - **`return_to`** -- `TRACE_RETURN_TO`; emitted by `op_return` when a
//!   traced process returns from a function.
//! - **`send`** -- `TRACE_SEND`; emitted by `op_send` after message delivery.
//! - **`recv`** -- `TRACE_RECEIVE`; emitted when a message enters the mailbox.
//! - **`spawn`** -- `TRACE_PROCS`; emitted by spawn BIFs after child PID.
//! - **`exit`** -- `TRACE_PROCS`; emitted by scheduler before `exit_process`.
//! - **`gc`** -- `TRACE_GC`; emitted by scheduler around `gc_minor`.
//!
//! OTP citations:
//! - `erts_trace_return_to`         erl_trace.c:1038
//! - `trace_send_session`           erl_trace.c:792
//! - `trace_receive_session`        erl_trace.c:871
//! - `trace_proc_spawn`             erl_trace.c:1384
//! - `trace_proc` / am_exit         erl_process.c:14216
//! - `trace_gc`                     erl_trace.c:1439

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RootRustHostConfig, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};
use dreamvm_trace::flags as trace_flags;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Build a scheduler with the `trace_events` fixture loaded.
///
/// Returns `(sched, trace_events_module)`.
fn build_sched_with_trace_events() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("trace_events");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table);
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    (sched, module)
}

/// Spawn a tracer helper process: parks waiting for a single message and
/// returns it.  Returns the tracer pid.
///
/// We use a synthetic DreamModule with:
///   LoopRec -> RemoveMessage -> Return
/// so it accepts any message once and exits.
fn spawn_tracer_process(sched: &mut Scheduler) -> dreamvm_term::Pid {
    use dreamvm_ir::{FunctionIr, Instruction, Label, PortableModuleAtomImage, Register};

    let module_atom: erly_symbols::Atom = "tracer_process".parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "run".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let func_name = atom_image.locus_of(&function_atom).expect("function locus");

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

    let tracer_module = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: func_name,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );

    let tracer_module = sched
        .activate_portable_module(Arc::new(tracer_module))
        .expect("activate exact tracer owner");
    let function = sched.atom_table().intern("run").expect("intern run");
    sched.spawn_activated_module(
        tracer_module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    )
}

/// Run the scheduler for up to `max_slots` slots, returning when both
/// `target_pid` and `tracer_pid` have exited, or panicking if either
/// is still running.
///
/// Returns the trace message delivered to the tracer (the first message
/// in the tracer's mailbox, which was the tracer's X[0] at exit).
fn drive_until_both_exit(
    sched: &mut Scheduler,
    target_pid: &dreamvm_term::Pid,
    tracer_pid: &dreamvm_term::Pid,
    max_slots: usize,
) -> Option<Term> {
    let mut target_done = false;
    let mut tracer_result: Option<Term> = None;

    for _ in 0..max_slots {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == target_pid => {
                target_done = true;
                let _ = value;
            }
            RunResult::Exited(pid, _, value) if &pid == tracer_pid => {
                tracer_result = Some(value);
            }
            RunResult::Exception(pid, err) if &pid == target_pid => {
                panic!("target process raised exception: {err:?}");
            }
            RunResult::Exception(pid, err) if &pid == tracer_pid => {
                panic!("tracer process raised exception: {err:?}");
            }
            _ => {}
        }

        if target_done && tracer_result.is_some() {
            return tracer_result;
        }
    }

    // If the tracer never received a message, it may still be Waiting.
    // That's an error for our trace tests.
    tracer_result
}

// ---------------------------------------------------------------------------
// send trace: TRACE_SEND
// ---------------------------------------------------------------------------

/// The send trace hook emits `{trace, From, send, Msg, To}` when a
/// TRACE_SEND-flagged process executes the `send` opcode.
///
/// Strategy: set TRACE_SEND on a process, run `trace_events:send_msg/2`
/// targeting a tracer, then assert the tracer received the message and
/// also check the send trace event was emitted.
///
/// Here we verify the "send" trace by checking the tracer process actually
/// received the message (which requires the send to have fired -- the
/// trace event itself lands in the tracer's mailbox but the tracer's receive
/// loop matches any term, so it will get the FIRST message that arrives).
///
/// Since the tracer IS the trace recipient, the trace message
/// `{trace, From, send, Msg, To}` arrives in the tracer's mailbox BEFORE
/// the payload `Msg` (send trace fires synchronously before message is
/// consumed). The tracer receives the trace tuple first and exits with it.
#[test]
fn send_trace_event_emitted() {
    let (mut sched, module) = build_sched_with_trace_events();

    let tracer_pid = spawn_tracer_process(&mut sched);
    let tracer_term = Term::pid(tracer_pid.clone());

    // Spawn the tracee and set TRACE_SEND before its first slot.
    let send_fn = sched.atom_table().intern("send_msg").expect("intern");
    let target_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: send_fn,
            args: vec![tracer_term.clone(), Term::int(42)],
        },
        SpawnOpts::default(),
    );

    // Set TRACE_SEND + tracer on the target process.
    sched
        .test_with_resident_mut_preserving_membership(&target_pid, |proc| {
            proc.flags.trace_flags |= trace_flags::TRACE_SEND;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("process exists");

    // Sync interp's trace_flags cache from the PCB.
    // Note: trace_flags are synced from the PCB to task.interp.trace_flags
    // at the START of each scheduler slot -- no explicit sync needed here.

    let result = drive_until_both_exit(&mut sched, &target_pid, &tracer_pid, 5_000);

    let msg = result.expect("tracer must receive a message");
    // The tracer receives the trace event (first thing in its mailbox).
    // Shape: {trace, From, send, Msg, To}
    if let ReprView::Tuple(elems) = msg.view() {
        assert_eq!(elems.len(), 5, "trace tuple must have 5 elements");
        assert!(
            matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "trace"),
            "first element must be 'trace'"
        );
        assert!(
            matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "send"),
            "third element must be 'send', got {:?}",
            elems[2]
        );
    } else {
        panic!("expected trace tuple, got {msg:?}");
    }
}

/// E3 verify-then-claim: `erlang:trace/3` `send` observes a message sent to a
/// NATIVE Rust process with zero native-specific machinery. The send-trace hook
/// fires on the SENDER's `send` opcode, before the shared `deliver_send`, so it
/// is target-agnostic: whether the destination is a bytecode process or a native
/// host pid, `{trace, From, send, Msg, To}` is emitted identically. This is the
/// observability claim `08-observability.md` makes ("message tracing observes the
/// mailbox seams, which native processes share with BEAM processes") -- proven,
/// not assumed.
///
/// Setup: a native `Echo` host is the send TARGET; a bytecode sender with
/// `TRACE_SEND` runs `trace_events:send_msg/2` at the native pid; a raw
/// (never-scheduled) tracer accumulates the event. The `To` element must be the
/// native pid.
#[test]
fn send_trace_fires_when_the_target_is_a_native_process() {
    use dreamvm_rust_process::RustProcess;

    /// A trivial native process; it only needs to exist as a send target.
    struct Echo;
    impl RustProcess for Echo {
        fn handle_message(&mut self, msg: Term) -> Vec<Term> {
            vec![msg]
        }
    }

    let (mut sched, module) = build_sched_with_trace_events();

    // The native host: a real pid in the same table, installed as a
    // scheduler-driven native process.
    let native_pid = sched
        .admit_root_rust_host(Echo, RootRustHostConfig::new(SpawnOpts::default(), "test"))
        .expect("test process capacity");
    let native_term = Term::pid(native_pid.clone());

    // A raw tracer: never scheduled, so its mailbox accumulates the send event.
    let tracer_pid = sched.test_admit_resident(SpawnOpts::default());

    // The bytecode sender targets the NATIVE pid.
    let send_fn = sched.atom_table().intern("send_msg").expect("intern");
    let sender_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: send_fn,
            args: vec![native_term, Term::int(42)],
        },
        SpawnOpts::default(),
    );
    sched
        .test_with_resident_mut_preserving_membership(&sender_pid, |proc| {
            proc.flags.trace_flags |= trace_flags::TRACE_SEND;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("sender exists");

    // Drive until the sender exits; the send trace fires synchronously in its
    // send opcode, so the event is in the raw tracer's mailbox by then.
    for _ in 0..5_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == sender_pid => break,
            RunResult::Exception(pid, err) if pid == sender_pid => {
                panic!("sender raised exception: {err:?}");
            }
            _ => {}
        }
    }

    let messages = sched
        .test_with_resident(&tracer_pid, |process| process.inbox.peek_all())
        .expect("tracer exists");

    let send_event = messages
        .iter()
        .find(|m| {
            matches!(m.view(), ReprView::Tuple(e) if e.len() == 5
                && matches!(e[2].view(), ReprView::Atom(a) if a.atom().as_str() == "send"))
        })
        .unwrap_or_else(|| {
            panic!("a send trace event to the native pid must reach the tracer; got {messages:?}")
        });

    let ReprView::Tuple(elems) = send_event.view() else {
        unreachable!("matched a 5-tuple")
    };
    assert!(
        matches!(elems[3].view(), ReprView::Int(42)),
        "the traced message payload must be 42; got {:?}",
        elems[3]
    );
    assert!(
        matches!(elems[4].view(), ReprView::Pid(p) if p == &native_pid),
        "the send-trace `To` element must be the native pid; got {:?}",
        elems[4]
    );
}

// ---------------------------------------------------------------------------
// recv trace: TRACE_RECEIVE
// ---------------------------------------------------------------------------

/// The recv trace hook emits `{trace, Pid, 'receive', Msg}` when a message
/// becomes visible in a TRACE_RECEIVE-flagged process's mailbox.
///
/// Strategy: send a message to a tracer-process directly, then run a second
/// process with TRACE_RECEIVE set that receives from its mailbox. The trace
/// event should land in the tracer's mailbox.
///
/// However, since the tracer IS the event recipient, and the tracer is also
/// the process doing the receive, the tracer would receive its OWN trace
/// event -- causing a loop. Instead we use a two-process setup:
/// (a) sender -- sends `hello` to receiver
/// (b) receiver (tracee) -- has TRACE_RECEIVE; receives the message;
///     trace event goes to a separate tracer process
/// (c) tracer -- separate process waiting for the trace event
///
/// For the simpler unit test, we directly plant a message in the tracee's
/// mailbox, then drive `recv_one/0`, and check the tracer got the event.
#[test]
fn recv_trace_event_emitted() {
    let (mut sched, module) = build_sched_with_trace_events();

    // Spawn the tracer and the receiver.
    let tracer_pid = spawn_tracer_process(&mut sched);

    let recv_fn = sched.atom_table().intern("recv_one").expect("intern");
    let receiver_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: recv_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Set TRACE_RECEIVE on the receiver.
    sched
        .test_with_resident_mut_preserving_membership(&receiver_pid, |proc| {
            proc.flags.trace_flags |= trace_flags::TRACE_RECEIVE;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("exists");
    // Trace before enqueue: OTP emits from handle_message_enqueued_tracing,
    // whether or not a later receive expression matches the message.
    sched.test_with_resident_ops(|residents| residents.send(&receiver_pid, Term::int(99)));

    let result = drive_until_both_exit(&mut sched, &receiver_pid, &tracer_pid, 5_000);
    let msg = result.expect("tracer must receive the recv trace event");

    // Shape: {trace, Pid, 'receive', Msg}
    if let ReprView::Tuple(elems) = msg.view() {
        assert_eq!(elems.len(), 4, "trace tuple must have 4 elements");
        assert!(
            matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "receive"),
            "third element must be 'receive'"
        );
        // The message payload must be 99.
        assert!(
            matches!(elems[3].view(), ReprView::Int(99)),
            "fourth element must be 99"
        );
    } else {
        panic!("expected trace tuple, got {msg:?}");
    }
}

/// Native Rust processes consume the same mailbox entries as bytecode
/// processes, so `TRACE_RECEIVE` must fire at the shared removal boundary, not
/// only at the interpreter's `RemoveMessage` opcode.
#[test]
fn recv_trace_event_emitted_for_native_process() {
    use std::sync::Mutex;

    use dreamvm_rust_process::RustProcess;

    struct Recorder(Arc<Mutex<Vec<dreamvm_term::OffHeapTerm>>>);
    impl RustProcess for Recorder {
        fn handle_message(&mut self, msg: Term) -> Vec<Term> {
            self.0
                .lock()
                .expect("recorder lock")
                .push(dreamvm_term::OffHeapTerm::detach(&msg));
            Vec::new()
        }
    }

    let (mut sched, _module) = build_sched_with_trace_events();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let native_pid = sched
        .admit_root_rust_host(
            Recorder(Arc::clone(&seen)),
            RootRustHostConfig::new(SpawnOpts::default(), "trace-recorder"),
        )
        .expect("test process capacity");
    let tracer_pid = sched.test_admit_resident(SpawnOpts::default());
    sched
        .test_with_resident_mut_preserving_membership(&native_pid, |proc| {
            proc.flags.trace_flags |= trace_flags::TRACE_RECEIVE;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("native process exists");

    assert!(
        sched.test_with_resident_ops(|residents| residents.send(&native_pid, Term::int(123))),
        "message delivery to native process"
    );
    let _ = sched.run_one();

    assert_eq!(
        *seen.lock().expect("recorder lock"),
        vec![dreamvm_term::OffHeapTerm::detach(&Term::int(123))],
        "native body receives the original term"
    );
    let events = sched
        .test_with_resident(&tracer_pid, |process| process.inbox.peek_all())
        .expect("tracer exists");
    assert!(
        events.iter().any(|event| {
            matches!(event.view(), ReprView::Tuple(e)
            if e.len() == 4
                && matches!(e[2].view(), ReprView::Atom(a)
                    if a.atom().as_str() == "receive")
                && matches!(e[3].view(), ReprView::Int(123)))
        }),
        "native receive trace event missing: {events:?}"
    );
}

/// Native receive applies the full seq-trace token state carried by the
/// message, rather than dropping it through the token-blind mailbox helper.
#[test]
fn native_receive_installs_and_resets_seq_trace_token() {
    use dreamvm_process::{MsgToken, SeqTraceToken};
    use dreamvm_rust_process::RustProcess;

    struct Sink;
    impl RustProcess for Sink {
        fn handle_message(&mut self, _msg: Term) -> Vec<Term> {
            Vec::new()
        }
    }

    let (mut sched, _module) = build_sched_with_trace_events();
    let native_pid = sched
        .admit_root_rust_host(
            Sink,
            RootRustHostConfig::new(SpawnOpts::default(), "seq-trace-sink"),
        )
        .expect("test process capacity");
    let tracer_pid = sched.test_admit_resident(SpawnOpts::default());
    let vm = sched.vm_registries();
    assert!(
        vm.system_seq_tracer
            .write()
            .expect("seq tracer registry")
            .replace(tracer_pid.clone())
            .is_none()
    );

    let arrived = SeqTraceToken {
        label: Term::int(77),
        serial_prev: 4,
        serial_curr: 5,
        recv: true,
        ..SeqTraceToken::default()
    };
    assert!(sched.test_with_resident_ops(|residents| {
        residents.settle_signal_message(
            &native_pid,
            None,
            Term::int(1),
            MsgToken::Token(Box::new(arrived)),
            false,
        )
    }));
    sched.wake_for_signal(native_pid.clone());
    let _ = sched.run_one();

    let installed = sched
        .test_with_resident(&native_pid, |process| process.flags.seq_trace_token.clone())
        .expect("native process exists")
        .expect("receive installs token");
    assert_eq!(installed.label, Term::int(77));
    assert_eq!(
        installed.serial_prev, 4,
        "receive retains the arrived LastCnt snapshot"
    );

    let events = sched
        .test_with_resident(&tracer_pid, |process| process.inbox.peek_all())
        .expect("seq tracer exists");
    let event = events
        .iter()
        .find(|event| {
            matches!(event.view(), ReprView::Tuple(top)
                if top.len() >= 3
                    && matches!(top[0].view(), ReprView::Atom(a)
                        if a.atom().as_str() == "seq_trace")
                    && matches!(top[1].view(), ReprView::Int(77)))
        })
        .unwrap_or_else(|| panic!("native seq receive event missing: {events:?}"));
    let ReprView::Tuple(top) = event.view() else {
        unreachable!()
    };
    let ReprView::Tuple(info) = top[2].view() else {
        panic!("seq receive info is not a tuple: {event:?}")
    };
    let ReprView::Tuple(serial) = info[1].view() else {
        panic!("seq receive serial is not a tuple: {event:?}")
    };
    assert!(
        matches!(serial[0].view(), ReprView::Int(4))
            && matches!(serial[1].view(), ReprView::Int(5)),
        "event and installed token must use the exact arrived snapshot: {event:?}"
    );

    assert!(sched.test_with_resident_ops(|residents| {
        residents.settle_signal_message(&native_pid, None, Term::int(9), MsgToken::Undefined, false)
    }));
    sched.wake_for_signal(native_pid.clone());
    let _ = sched.run_one();
    let preserved = sched
        .test_with_resident(&native_pid, |process| process.flags.seq_trace_token.clone())
        .expect("native process exists")
        .expect("undefined token preserves receiver state");
    assert_eq!(preserved.label, Term::int(77));
    assert_eq!(preserved.serial_prev, 4);

    assert!(sched.test_with_resident_ops(|residents| {
        residents.settle_signal_message(&native_pid, None, Term::int(2), MsgToken::Nil, false)
    }));
    sched.wake_for_signal(native_pid.clone());
    let _ = sched.run_one();
    assert!(
        sched
            .test_with_resident(&native_pid, |process| process
                .flags
                .seq_trace_token
                .is_none())
            .expect("native process exists"),
        "an explicit MsgToken::Nil resets the native receiver token"
    );
    *vm.system_seq_tracer.write().expect("seq tracer registry") = None;
}

// ---------------------------------------------------------------------------
// spawn trace: TRACE_PROCS (spawn event)
// ---------------------------------------------------------------------------

/// The spawn trace hook emits `{trace, Parent, spawn, Child, {M, F, Args}}`.
///
/// Strategy: set TRACE_PROCS on a process, run `trace_events:spawn_child/0`,
/// check the tracer receives the spawn event.
#[test]
fn spawn_trace_event_emitted() {
    let (mut sched, module) = build_sched_with_trace_events();

    let tracer_pid = spawn_tracer_process(&mut sched);

    let spawn_fn = sched.atom_table().intern("spawn_child").expect("intern");
    let spawner_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: spawn_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Set TRACE_PROCS on the spawner.
    sched
        .test_with_resident_mut_preserving_membership(&spawner_pid, |proc| {
            proc.flags.trace_flags |= trace_flags::TRACE_PROCS;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("exists");
    // trace_flags synced at slot entry.

    // Drive the spawner to exit; it will also drain the child's single slot.
    // The tracer collects the spawn event.
    let result = drive_until_both_exit(&mut sched, &spawner_pid, &tracer_pid, 5_000);
    let msg = result.expect("tracer must receive spawn event");

    // Shape: {trace, Parent, spawn, Child, {M, F, Args}}
    if let ReprView::Tuple(elems) = msg.view() {
        assert_eq!(elems.len(), 5, "trace tuple must have 5 elements");
        assert!(
            matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "trace"),
            "first element must be 'trace'"
        );
        assert!(
            matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "spawn"),
            "third element must be 'spawn'"
        );
        // elems[3] is the child pid.
        assert!(
            matches!(elems[3].view(), ReprView::Pid(_)),
            "fourth element must be a pid (child)"
        );
        // elems[4] is {M, F, Args}
        assert!(
            matches!(elems[4].view(), ReprView::Tuple(t) if t.len() == 3),
            "fifth element must be a 3-tuple {{M, F, Args}}"
        );
    } else {
        panic!("expected trace tuple, got {msg:?}");
    }
}

// ---------------------------------------------------------------------------
// exit trace: TRACE_PROCS (exit event)
// ---------------------------------------------------------------------------

/// The exit trace hook emits `{trace, Pid, exit, Reason}` when a process
/// with `TRACE_PROCS` exits normally.
///
/// Strategy: run `trace_events:do_gc/0` (exits normally returning `ok`),
/// set TRACE_PROCS, and check the tracer receives `{trace, Pid, exit, normal}`.
#[test]
fn exit_trace_event_emitted() {
    let (mut sched, module) = build_sched_with_trace_events();

    let tracer_pid = spawn_tracer_process(&mut sched);

    let do_gc_fn = sched.atom_table().intern("do_gc").expect("intern");
    let target_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: do_gc_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Set TRACE_PROCS on the target.
    sched
        .test_with_resident_mut_preserving_membership(&target_pid, |proc| {
            proc.flags.trace_flags |= trace_flags::TRACE_PROCS;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("exists");
    // Note: trace_flags are synced from the PCB to task.interp.trace_flags
    // at the START of each scheduler slot -- no explicit sync needed here.

    let result = drive_until_both_exit(&mut sched, &target_pid, &tracer_pid, 5_000);
    let msg = result.expect("tracer must receive exit event");

    // Shape: {trace, Pid, exit, Reason}
    if let ReprView::Tuple(elems) = msg.view() {
        assert_eq!(elems.len(), 4, "trace tuple must have 4 elements");
        assert!(
            matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == "exit"),
            "third element must be 'exit'"
        );
        assert!(
            matches!(elems[3].view(), ReprView::Atom(a) if a.atom().as_str() == "normal"),
            "fourth element must be 'normal'"
        );
    } else {
        panic!("expected trace tuple, got {msg:?}");
    }
}

// ---------------------------------------------------------------------------
// gc trace: TRACE_GC (gc_major_start / gc_major_end pair)
// ---------------------------------------------------------------------------

/// The GC trace emits `{trace, Pid, gc_major_start, Info}` and
/// `{trace, Pid, gc_major_end, Info}` around each collection this fixture runs.
///
/// Strategy: run `trace_events:do_gc/0` which calls `erlang:garbage_collect/0`,
/// set TRACE_GC, check the tracer receives BOTH events.
///
/// The tags are `major`, not `minor`: `erlang:garbage_collect/0` is
/// `erts_internal:garbage_collect(major)`, which sets `F_NEED_FULLSWEEP` and so
/// takes OTP's `do_major_collection` branch (`bif.c:4071`, `erl_gc.c:827`).
///
/// Since the tracer only waits for ONE message (the `spawn_tracer_process`
/// helper), we have to modify the test to use a tracer that collects two
/// messages. We verify that at least one of the two gc events lands -- the
/// tracer takes the first one (gc_major_start).
#[test]
fn gc_trace_event_emitted() {
    let (mut sched, module) = build_sched_with_trace_events();

    let tracer_pid = spawn_tracer_process(&mut sched);

    let do_gc_fn = sched.atom_table().intern("do_gc").expect("intern");
    let target_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: do_gc_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Set TRACE_GC on the target.
    sched
        .test_with_resident_mut_preserving_membership(&target_pid, |proc| {
            proc.flags.trace_flags |= trace_flags::TRACE_GC;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("exists");
    // Note: trace_flags are synced from the PCB to task.interp.trace_flags
    // at the START of each scheduler slot -- no explicit sync needed here.

    let result = drive_until_both_exit(&mut sched, &target_pid, &tracer_pid, 5_000);
    let msg = result.expect("tracer must receive gc trace event");

    // Shape: {trace, Pid, gc_major_start | gc_major_end, Info}
    if let ReprView::Tuple(elems) = msg.view() {
        assert_eq!(elems.len(), 4, "trace tuple must have 4 elements");
        assert!(
            matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "trace"),
            "first element must be 'trace'"
        );
        let tag = match elems[2].view() {
            ReprView::Atom(a) => a.atom().as_str().to_string(),
            _ => panic!("third element must be an atom tag"),
        };
        assert!(
            tag == "gc_major_start" || tag == "gc_major_end",
            "tag must be gc_major_start or gc_major_end, got {tag}"
        );
        // Info is a 12-key proplist matching OTP 29.0.5 (wordsize, heap_size,
        // old_heap_block_size, etc. -- see emit_gc_event for the full key list).
        assert!(
            matches!(elems[3].view(), ReprView::Cons(_, _) | ReprView::Nil),
            "fourth element must be a list (proplist)"
        );
    } else {
        panic!("expected trace tuple, got {msg:?}");
    }
}

/// F5 fix: the gc start event must arrive in the tracer mailbox BEFORE the end
/// event -- i.e. start is emitted before the sweep runs, end after.
///
/// OTP authority: `erl_trace.c:1439` -- `trace_gc(p, am_gc_major_start, ...)`
/// precedes the GC call; `am_gc_major_end` follows it.
///
/// Strategy: spawn a raw (never-scheduled) tracer process whose mailbox
/// accumulates messages without consuming them, enable TRACE_GC on the target,
/// run `do_gc/0`, then inspect the tracer mailbox directly. `do_gc/0` calls
/// `erlang:garbage_collect/0`, a full sweep, so the first message must be
/// `gc_major_start` and the second `gc_major_end`.
#[test]
fn gc_trace_start_emitted_before_end() {
    let (mut sched, module) = build_sched_with_trace_events();

    // Raw process: never scheduled, accumulates messages in its mailbox.
    let tracer_pid = sched.test_admit_resident(SpawnOpts::default());

    let do_gc_fn = sched.atom_table().intern("do_gc").expect("intern");
    let target_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: do_gc_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Enable TRACE_GC on the target, pointing at our raw tracer.
    sched
        .test_with_resident_mut_preserving_membership(&target_pid, |proc| {
            proc.flags.trace_flags |= trace_flags::TRACE_GC;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("target exists");

    // Drive until the target exits. The tracer is never scheduled -- its
    // mailbox accumulates all gc start + end messages.
    for _ in 0..5_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == target_pid => break,
            RunResult::Exception(pid, err) if pid == target_pid => {
                panic!("target raised exception: {err:?}");
            }
            _ => {}
        }
    }

    // Inspect the raw tracer mailbox.
    let messages = sched
        .test_with_resident(&tracer_pid, |process| process.inbox.peek_all())
        .expect("tracer exists");

    // Must have received at least gc_minor_start + gc_minor_end.
    assert!(
        messages.len() >= 2,
        "expected at least 2 GC trace messages, got {}",
        messages.len()
    );

    // Extract the tag atom from a `{trace, Pid, Tag, Info}` tuple.
    fn tag(msg: &Term) -> String {
        if let ReprView::Tuple(elems) = msg.view()
            && let ReprView::Atom(a) = elems[2].view()
        {
            return a.atom().as_str().to_string();
        }
        panic!("expected trace tuple, got {msg:?}");
    }

    // First message must be gc_major_start, second gc_major_end.
    // (Additional pairs may follow if the target triggers GC more than once.)
    assert_eq!(
        tag(&messages[0]),
        "gc_major_start",
        "first GC trace event must be gc_major_start; got '{}'",
        tag(&messages[0])
    );
    assert_eq!(
        tag(&messages[1]),
        "gc_major_end",
        "second GC trace event must be gc_major_end; got '{}'",
        tag(&messages[1])
    );
}

// ---------------------------------------------------------------------------
// return_to trace: TRACE_RETURN_TO
// ---------------------------------------------------------------------------

/// The `return_to` trace emits `{trace, Pid, return_to, {M, F, Arity}}` ONLY
/// when returning from a function that carried a `[local]` call-trace
/// breakpoint -- NOT for every return while the process merely has the
/// `return_to` flag set. OTP arms the `beam_return_to_trace` marker at the call
/// site of a locally-breakpointed callee (`beam_bp.c:1221`), so a return from
/// an untraced frame never fires `return_to`; the reported MFA is the CALLER
/// (the frame being returned TO). See `erts_trace_return_to`, `erl_trace.c:1038`,
/// and the `local && F_TRACE_RETURN_TO` gate at `erl_trace.c:1300`.
///
/// Strategy: install a `[local]` breakpoint on `add/2` ONLY, set
/// `TRACE_CALLS | TRACE_RETURN_TO` (OTP requires the `call` flag for the
/// breakpoint to fire, and only a fired LOCAL breakpoint arms `return_to`), run
/// `call_add/2` (which calls `add/2` twice, both non-tail), and assert every
/// `return_to` reports the caller `call_add/2`. `call_add/2` itself has no
/// breakpoint, so its own return to the spawn entry must NOT fire `return_to`.
#[test]
fn return_to_trace_event_emitted() {
    use dreamvm_trace::registry::{MatchSpecValue, MfaKey};

    let (mut sched, module) = build_sched_with_trace_events();

    // Raw process: never scheduled, accumulates trace messages in its mailbox.
    let tracer_pid = sched.test_admit_resident(SpawnOpts::default());

    // Install a `[local]` call-trace breakpoint on `{trace_events, add, 2}`
    // ONLY, the function being RETURNED FROM. `return_to` arms only for LOCAL
    // breakpoints, so this belongs solely to the distinct local surface.
    {
        let vm = sched.vm_registries();
        let mut map = vm.trace.write().unwrap();
        let reg = map.get_or_default_mut(0 /* SESSION_DEFAULT */);
        let key = MfaKey {
            module: "trace_events".to_string(),
            function: "add".to_string(),
            arity: 2,
        };
        reg.local_patterns.insert(key, MatchSpecValue::Enable);
        vm.sessions_with_patterns
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    let call_add_fn = sched.atom_table().intern("call_add").expect("intern");
    let target_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: call_add_fn,
            args: vec![Term::int(3), Term::int(4)],
        },
        SpawnOpts::default(),
    );

    let flags = trace_flags::TRACE_CALLS | trace_flags::TRACE_RETURN_TO;
    sched
        .test_with_resident_mut_preserving_membership(&target_pid, |proc| {
            proc.flags.trace_flags |= flags;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("exists");
    // Register the tracee in the default session's tracees map so the session
    // walk resolves the per-session tracer (mirrors erlang:trace/3).
    {
        let vm = sched.vm_registries();
        let mut map = vm.trace.write().unwrap();
        let reservation = map
            .reserve_selected_tracee(0, 1)
            .expect("reserve selected tracee");
        drop(
            map.publish_selected_tracee(
                &reservation,
                target_pid.clone(),
                dreamvm_trace::registry::SelectedTraceePublication::Set {
                    flags,
                    association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                        dreamvm_trace::registry::SelectedTraceDestination::Process(
                            tracer_pid.clone(),
                        ),
                    ),
                },
            )
            .expect("publish exact selected tracee"),
        );
    }

    // Drive the tracee to exit; the raw tracer accumulates every trace message.
    for _ in 0..5_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == target_pid => break,
            RunResult::Exception(pid, err) if pid == target_pid => {
                panic!("target raised exception: {err:?}");
            }
            _ => {}
        }
    }

    let messages = sched
        .test_with_resident(&tracer_pid, |process| process.inbox.peek_all())
        .expect("tracer exists");

    // Partition into `call` (for add/2) and `return_to` (to call_add/2) events.
    let event_kind = |m: &Term| -> Option<String> {
        if let ReprView::Tuple(elems) = m.view()
            && elems.len() >= 3
            && let ReprView::Atom(a) = elems[2].view()
        {
            return Some(a.atom().as_str().to_string());
        }
        None
    };
    let return_tos: Vec<&Term> = messages
        .iter()
        .filter(|m| event_kind(m).as_deref() == Some("return_to"))
        .collect();

    // `add/2` is called twice (both non-tail), so it returns to `call_add/2`
    // twice -- two `return_to` events. The exact count is bytecode-determined;
    // the load-bearing invariant is that EVERY `return_to` targets the locally
    // -breakpointed callee's caller, `call_add/2`, and none targets an untraced
    // frame's caller (the over-emission bug this guards against).
    assert!(
        !return_tos.is_empty(),
        "tracer must receive at least one return_to event; got {messages:?}"
    );
    for rt in &return_tos {
        let ReprView::Tuple(elems) = rt.view() else {
            panic!("return_to event must be a tuple; got {rt:?}");
        };
        assert_eq!(
            elems.len(),
            4,
            "return_to tuple must have 4 elements: {rt:?}"
        );
        let ReprView::Tuple(mfa) = elems[3].view() else {
            panic!("return_to element 4 must be {{M,F,A}}; got {:?}", elems[3]);
        };
        assert_eq!(mfa.len(), 3, "return_to MFA must be a 3-tuple: {rt:?}");
        assert!(
            matches!(mfa[0].view(), ReprView::Atom(a) if a.atom().as_str() == "trace_events"),
            "return_to MFA module must be trace_events; got {:?}",
            mfa[0]
        );
        assert!(
            matches!(mfa[1].view(), ReprView::Atom(a) if a.atom().as_str() == "call_add"),
            "return_to must report the CALLER call_add/2, not the returned-from \
             frame or an untraced frame; got {:?}",
            mfa[1]
        );
        assert!(
            matches!(mfa[2].view(), ReprView::Int(2)),
            "return_to caller arity must be 2; got {:?}",
            mfa[2]
        );
    }
}

/// A stacked chain of locally-traced TAIL calls collapses to a SINGLE
/// `return_to`, matching OTP 29 -- not one `return_to` per stacked frame.
///
/// `run_chain/1` calls `chain_f/1` NON-tail; `chain_f` tail-calls `chain_g`,
/// which tail-calls `chain_h`. With a `[local]` breakpoint on all three of
/// `chain_f`/`chain_g`/`chain_h` and the process carrying `return_to`, OTP
/// pushes only ONE `beam_return_to_trace` continuation for the whole
/// stacked-tail run (`beam_bp.c` `do_call_trace`, the `!return_to_trace`
/// guard) and `i_return_to_trace` (`emu/trace_instrs.tab`) walks the
/// continuation chain once. The trace consumer therefore sees the three
/// `call` events followed by exactly ONE `return_to` reporting the shared
/// caller `{trace_events, run_chain, 1}`.
///
/// OTP 29.0.5 oracle (probed live, `trace_pattern([local])` on the three chain
/// functions + `trace(Runner, true, [call, return_to])`):
/// ```text
/// {trace, P, call, {trace_events, chain_f, [10]}}
/// {trace, P, call, {trace_events, chain_g, [11]}}
/// {trace, P, call, {trace_events, chain_h, [12]}}
/// {trace, P, return_to, {trace_events, run_chain, 1}}   %% exactly ONE
/// ```
///
/// Before the collapse fix DREAM emitted THREE `return_to` events (one per
/// stacked sentinel frame + the real caller frame), all targeting
/// `run_chain/1` -- the over-emission this test guards against. See the
/// `tail_chain_has_return_to` collapse gate in `dreamvm-interp`.
#[test]
fn stacked_tail_return_to_collapses_to_one() {
    use dreamvm_trace::registry::{MatchSpecValue, MfaKey};

    let (mut sched, module) = build_sched_with_trace_events();

    // Raw process: never scheduled, accumulates trace messages in its mailbox.
    let tracer_pid = sched.test_admit_resident(SpawnOpts::default());

    // Install `[local]` call-trace breakpoints on all three stacked-tail
    // callees. `return_to` arms only for LOCAL breakpoints, so the distinct
    // local surface must carry each key.
    {
        let vm = sched.vm_registries();
        let mut map = vm.trace.write().unwrap();
        let reg = map.get_or_default_mut(0 /* SESSION_DEFAULT */);
        for func in ["chain_f", "chain_g", "chain_h"] {
            let key = MfaKey {
                module: "trace_events".to_string(),
                function: func.to_string(),
                arity: 1,
            };
            reg.local_patterns.insert(key, MatchSpecValue::Enable);
        }
        vm.sessions_with_patterns
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    let run_chain_fn = sched.atom_table().intern("run_chain").expect("intern");
    let target_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_chain_fn,
            args: vec![Term::int(10)],
        },
        SpawnOpts::default(),
    );

    let flags = trace_flags::TRACE_CALLS | trace_flags::TRACE_RETURN_TO;
    sched
        .test_with_resident_mut_preserving_membership(&target_pid, |proc| {
            proc.flags.trace_flags |= flags;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("exists");
    {
        let vm = sched.vm_registries();
        let mut map = vm.trace.write().unwrap();
        let reservation = map
            .reserve_selected_tracee(0, 1)
            .expect("reserve selected tracee");
        drop(
            map.publish_selected_tracee(
                &reservation,
                target_pid.clone(),
                dreamvm_trace::registry::SelectedTraceePublication::Set {
                    flags,
                    association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                        dreamvm_trace::registry::SelectedTraceDestination::Process(
                            tracer_pid.clone(),
                        ),
                    ),
                },
            )
            .expect("publish exact selected tracee"),
        );
    }

    // Drive the tracee to exit; the raw tracer accumulates every trace message.
    for _ in 0..5_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == target_pid => break,
            RunResult::Exception(pid, err) if pid == target_pid => {
                panic!("target raised exception: {err:?}");
            }
            _ => {}
        }
    }

    let messages = sched
        .test_with_resident(&tracer_pid, |process| process.inbox.peek_all())
        .expect("tracer exists");

    let event_kind = |m: &Term| -> Option<String> {
        if let ReprView::Tuple(elems) = m.view()
            && elems.len() >= 3
            && let ReprView::Atom(a) = elems[2].view()
        {
            return Some(a.atom().as_str().to_string());
        }
        None
    };

    let calls: Vec<&Term> = messages
        .iter()
        .filter(|m| event_kind(m).as_deref() == Some("call"))
        .collect();
    let return_tos: Vec<&Term> = messages
        .iter()
        .filter(|m| event_kind(m).as_deref() == Some("return_to"))
        .collect();

    // Three `call` events (chain_f/g/h), one for each locally-traced tail call.
    assert_eq!(
        calls.len(),
        3,
        "expected 3 call events (chain_f/g/h); got {messages:?}"
    );

    // THE COLLAPSE INVARIANT: OTP emits exactly ONE return_to for the whole
    // stacked-tail chain, not one per frame.
    assert_eq!(
        return_tos.len(),
        1,
        "stacked-tail chain must collapse to ONE return_to (OTP parity); \
         got {} -- {messages:?}",
        return_tos.len()
    );

    // The single return_to reports the shared caller `{trace_events, run_chain, 1}`.
    let rt = return_tos[0];
    let ReprView::Tuple(elems) = rt.view() else {
        panic!("return_to event must be a tuple; got {rt:?}");
    };
    assert_eq!(
        elems.len(),
        4,
        "return_to tuple must have 4 elements: {rt:?}"
    );
    let ReprView::Tuple(mfa) = elems[3].view() else {
        panic!("return_to element 4 must be {{M,F,A}}; got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3, "return_to MFA must be a 3-tuple: {rt:?}");
    assert!(
        matches!(mfa[0].view(), ReprView::Atom(a) if a.atom().as_str() == "trace_events"),
        "return_to MFA module must be trace_events; got {:?}",
        mfa[0]
    );
    assert!(
        matches!(mfa[1].view(), ReprView::Atom(a) if a.atom().as_str() == "run_chain"),
        "collapsed return_to must report the shared caller run_chain/1; got {:?}",
        mfa[1]
    );
    assert!(
        matches!(mfa[2].view(), ReprView::Int(1)),
        "return_to caller arity must be 1; got {:?}",
        mfa[2]
    );
}
