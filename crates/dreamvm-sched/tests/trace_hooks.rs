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
//! - **`return_to`**, `TRACE_RETURN_TO`; emitted by `op_return` when a
//!   traced process returns from a function.
//! - **`send`**, `TRACE_SEND`; emitted by `op_send` after message delivery.
//! - **`recv`**, `TRACE_RECEIVE`; emitted when a message enters the mailbox.
//! - **`spawn`**, `TRACE_PROCS`; emitted by spawn BIFs after child PID.
//! - **`exit`**, `TRACE_PROCS`; emitted by scheduler before `exit_process`.
//! - **`gc`**, `TRACE_GC`; emitted by scheduler around `gc_minor`.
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
use dreamvm_etf::owned_to_etf;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RootRustHostConfig, RunResult, Scheduler};
use dreamvm_term::OwnedTerm;
use dreamvm_trace::flags as trace_flags;
use erly_etf::Term;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

// Bytecode targets and the real waiting tracer use the production interpreter
// stack. Pure native receive cases keep their ordinary test-thread execution.
fn on_beam_stack(name: &'static str, run: fn()) {
    std::thread::Builder::new()
        .name(name.into())
        .stack_size(dreamvm_sched::BEAM_INTERP_STACK_SIZE)
        .spawn(run)
        .expect("spawn production-sized BEAM driver")
        .join()
        .unwrap_or_else(|incident| std::panic::resume_unwind(incident));
}

/// Build a scheduler with the `trace_events` fixture loaded.
///
/// Returns `(sched, trace_events_module)`.
fn build_sched_with_trace_events() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("trace_events");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("otp/erlang"))
        .expect("parse real OTP erlang wrappers");
    let wrappers = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
        .expect("lower real OTP erlang wrappers");
    sched
        .activate_portable_module(Arc::new(wrappers))
        .expect("activate OTP wrappers");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    (sched, module)
}

/// Spawn the committed waiting fixture and retain its trace mailbox.
fn spawn_tracer_process(sched: &mut Scheduler) -> dreamvm_term::Pid {
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("waiting_suspend"))
        .expect("parse real waiting fixture");
    let module = lower(&repr, &BifTable::new()).expect("lower real waiting fixture");
    let owner = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate real tracer owner");
    let function = sched
        .atom_table()
        .intern("watched")
        .expect("intern waiting entry");
    let pid = sched.spawn_activated_module(
        owner,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..2_000 {
        match sched.run_one() {
            RunResult::Waiting(waiting) if waiting == pid => return pid,
            RunResult::Exited(exited, reason, value) if exited == pid => panic!(
                "tracer startup exited {reason:?}: {:?}",
                owned_to_etf(value)
            ),
            RunResult::Exception(
                exited,
                dreamvm_sched::InterpError::OwnedUncaughtException(exception),
            ) if exited == pid => {
                let (class, _, reason, stacktrace) = exception.into_parts();
                panic!(
                    "tracer startup raised {class:?}: {:?}, stacktrace: {:?}",
                    owned_to_etf(reason),
                    owned_to_etf(stacktrace)
                );
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("tracer startup failed: {error:?}")
            }
            _ => {}
        }
    }
    panic!("real tracer did not reach its receive park");
}

/// Run the target within its existing slot bound, then detach the parked
/// tracer's first message through the selected mailbox owner.
fn drive_until_target_exit(
    sched: &mut Scheduler,
    target_pid: &dreamvm_term::Pid,
    tracer_pid: &dreamvm_term::Pid,
    max_slots: usize,
) -> Option<Term> {
    drive_until_target_exit_messages(sched, target_pid, tracer_pid, max_slots)
        .into_iter()
        .next()
}

fn drive_until_target_exit_messages(
    sched: &mut Scheduler,
    target_pid: &dreamvm_term::Pid,
    tracer_pid: &dreamvm_term::Pid,
    max_slots: usize,
) -> Vec<Term> {
    let mut target_done = false;
    let mut tracer_result: Option<Term> = None;

    for _ in 0..max_slots {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if &pid == target_pid => {
                target_done = true;
                let _ = value;
            }
            RunResult::Exited(pid, _, value) if &pid == tracer_pid => {
                tracer_result = Some(owned_to_etf(value).expect("portable tracer return"));
            }
            RunResult::Exception(pid, err) if &pid == target_pid => {
                panic!("target process raised exception: {err:?}");
            }
            RunResult::Exception(pid, err) if &pid == tracer_pid => {
                panic!("tracer process raised exception: {err:?}");
            }
            _ => {}
        }

        if target_done {
            return take_messages(sched, tracer_pid);
        }
    }

    panic!("trace target exceeded its scheduler slot budget: {tracer_result:?}")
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
/// received the message (which requires the send to have fired, the
/// trace event itself lands in the tracer's mailbox but the tracer's receive
/// loop matches any term, so it will get the FIRST message that arrives).
///
/// Since the tracer IS the trace recipient, the trace message
/// `{trace, From, send, Msg, To}` arrives in the tracer's mailbox BEFORE
/// the payload `Msg` (send trace fires synchronously before message is
/// consumed). The parked tracer retains the trace tuple first for owner-mediated extraction.
#[test]
fn send_trace_event_emitted() {
    on_beam_stack(
        "send_trace_event_emitted",
        send_trace_event_emitted_on_beam_stack,
    );
}

fn send_trace_event_emitted_on_beam_stack() {
    let (mut sched, module) = build_sched_with_trace_events();

    let tracer_pid = spawn_tracer_process(&mut sched);
    let tracer_term = owned_pid(&mut sched, tracer_pid.clone());

    // Spawn the tracee and set TRACE_SEND before its first slot.
    let send_fn = sched.atom_table().intern("send_msg").expect("intern");
    let target_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: send_fn,
            args: vec![
                tracer_term.clone(),
                OwnedTerm::portable_small(42).expect("small fixture argument"),
            ],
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
    register_tracee(
        &mut sched,
        &target_pid,
        &tracer_pid,
        trace_flags::TRACE_SEND,
    );

    // Sync interp's trace_flags cache from the PCB.
    // Note: trace_flags are synced from the PCB to task.interp.trace_flags
    // at the START of each scheduler slot, no explicit sync needed here.

    let result = drive_until_target_exit(&mut sched, &target_pid, &tracer_pid, 5_000);

    let msg = result.expect("tracer must receive a message");
    // The tracer receives the trace event (first thing in its mailbox).
    // Shape: {trace, From, send, Msg, To}
    if let Term::Tuple(elems) = &msg {
        assert_eq!(elems.len(), 5, "trace tuple must have 5 elements");
        assert!(
            matches!(&elems[0], Term::Atom(a) if a.as_str() == "trace"),
            "first element must be 'trace'"
        );
        assert!(
            matches!(&elems[2], Term::Atom(a) if a.as_str() == "send"),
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
/// mailbox seams, which native processes share with BEAM processes"), proven,
/// not assumed.
///
/// Setup: a native `Echo` host is the send TARGET; a bytecode sender with
/// `TRACE_SEND` runs `trace_events:send_msg/2` at the native pid; a raw
/// (never-scheduled) tracer accumulates the event. The `To` element must be the
/// native pid.
#[test]
fn send_trace_fires_when_the_target_is_a_native_process() {
    on_beam_stack(
        "send_trace_fires_when_the_target_is_a_native_process",
        send_trace_fires_when_the_target_is_a_native_process_on_beam_stack,
    );
}

fn send_trace_fires_when_the_target_is_a_native_process_on_beam_stack() {
    use dreamvm_rust_process::RustProcess;

    /// A trivial native process; it only needs to exist as a send target.
    struct Echo;
    impl RustProcess for Echo {
        fn handle_message_owned(&mut self, msg: OwnedTerm) -> Vec<OwnedTerm> {
            vec![msg]
        }
    }

    let (mut sched, module) = build_sched_with_trace_events();

    // The native host: a real pid in the same table, installed as a
    // scheduler-driven native process.
    let native_pid = sched
        .admit_root_rust_host(Echo, RootRustHostConfig::new(SpawnOpts::default(), "test"))
        .expect("test process capacity");
    let native_term = owned_pid(&mut sched, native_pid.clone());
    let expected_native = owned_to_etf(native_term.clone()).expect("native PID exports");

    // A raw tracer: never scheduled, so its mailbox accumulates the send event.
    let _ = sched.run_one(); // Claim the selected resident home before ingress.
    let tracer_pid = sched.test_admit_resident(SpawnOpts::default());

    // The bytecode sender targets the NATIVE pid.
    let send_fn = sched.atom_table().intern("send_msg").expect("intern");
    let sender_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: send_fn,
            args: vec![
                native_term,
                OwnedTerm::portable_small(42).expect("small fixture argument"),
            ],
        },
        SpawnOpts::default(),
    );
    sched
        .test_with_resident_mut_preserving_membership(&sender_pid, |proc| {
            proc.flags.trace_flags |= trace_flags::TRACE_SEND;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("sender exists");
    register_tracee(
        &mut sched,
        &sender_pid,
        &tracer_pid,
        trace_flags::TRACE_SEND,
    );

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

    let messages = take_messages(&mut sched, &tracer_pid);

    let send_event = messages
        .iter()
        .find(|m| {
            matches!(&m, Term::Tuple(e) if e.len() == 5
                && matches!(&e[2], Term::Atom(a) if a.as_str() == "send"))
        })
        .unwrap_or_else(|| {
            panic!("a send trace event to the native pid must reach the tracer; got {messages:?}")
        });

    let Term::Tuple(elems) = &send_event else {
        unreachable!("matched a 5-tuple")
    };
    assert!(
        matches!(&elems[3], Term::SmallInteger(42)),
        "the traced message payload must be 42; got {:?}",
        elems[3]
    );
    assert!(
        matches!(&elems[4], Term::Pid(p) if matches!(&expected_native, Term::Pid(expected) if p == expected)),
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
/// event, causing a loop. Instead we use a two-process setup:
/// (a) sender, sends `hello` to receiver
/// (b) receiver (tracee), has TRACE_RECEIVE; receives the message;
///     trace event goes to a separate tracer process
/// (c) tracer, separate process waiting for the trace event
///
/// For the simpler unit test, we directly plant a message in the tracee's
/// mailbox, then drive `recv_one/0`, and check the tracer got the event.
#[test]
fn recv_trace_event_emitted() {
    on_beam_stack(
        "recv_trace_event_emitted",
        recv_trace_event_emitted_on_beam_stack,
    );
}

fn recv_trace_event_emitted_on_beam_stack() {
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
    register_tracee(
        &mut sched,
        &receiver_pid,
        &tracer_pid,
        trace_flags::TRACE_RECEIVE,
    );
    // Trace before enqueue: OTP emits from handle_message_enqueued_tracing,
    // whether or not a later receive expression matches the message.
    sched.test_deliver_owned_message(
        &receiver_pid,
        OwnedTerm::portable_small(99).expect("small fixture argument"),
    );

    let result = drive_until_target_exit(&mut sched, &receiver_pid, &tracer_pid, 5_000);
    let msg = result.expect("tracer must receive the recv trace event");

    // Shape: {trace, Pid, 'receive', Msg}
    if let Term::Tuple(elems) = &msg {
        assert_eq!(elems.len(), 4, "trace tuple must have 4 elements");
        assert!(
            matches!(&elems[2], Term::Atom(a) if a.as_str() == "receive"),
            "third element must be 'receive'"
        );
        // The message payload must be 99.
        assert!(
            matches!(&elems[3], Term::SmallInteger(99)),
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

    struct Recorder(Arc<Mutex<Vec<erly_etf::Term>>>);
    impl RustProcess for Recorder {
        fn handle_message_owned(&mut self, msg: OwnedTerm) -> Vec<OwnedTerm> {
            self.0
                .lock()
                .expect("recorder lock")
                .push(owned_to_etf(msg).expect("native received portable payload"));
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
    let _ = sched.run_one(); // Claim the selected resident home before ingress.
    let tracer_pid = sched.test_admit_resident(SpawnOpts::default());
    sched
        .test_with_resident_mut_preserving_membership(&native_pid, |proc| {
            proc.flags.trace_flags |= trace_flags::TRACE_RECEIVE;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("native process exists");
    register_tracee(
        &mut sched,
        &native_pid,
        &tracer_pid,
        trace_flags::TRACE_RECEIVE,
    );

    assert!(
        sched.test_deliver_owned_message(
            &native_pid,
            OwnedTerm::portable_small(123).expect("small fixture argument")
        ),
        "message delivery to native process"
    );
    for _ in 0..5_000 {
        let _ = sched.run_one();
        if !seen.lock().expect("recorder lock").is_empty() {
            break;
        }
    }

    assert_eq!(
        *seen.lock().expect("recorder lock"),
        vec![erly_etf::Term::SmallInteger(123)],
        "native body receives the original term"
    );
    let events = take_messages(&mut sched, &tracer_pid);
    assert!(
        events.iter().any(|event| {
            matches!(&event, Term::Tuple(e)
            if e.len() == 4
                && matches!(&e[2], Term::Atom(a)
                    if a.as_str() == "receive")
                && matches!(&e[3], Term::SmallInteger(123)))
        }),
        "native receive trace event missing: {events:?}"
    );
}

/// Native receive applies the full seq-trace token state carried by the
/// message, rather than dropping it through the token-blind mailbox helper.
#[test]
fn native_receive_installs_and_resets_seq_trace_token() {
    use dreamvm_rust_process::RustProcess;

    struct Sink;
    impl RustProcess for Sink {
        fn handle_message_owned(&mut self, _msg: OwnedTerm) -> Vec<OwnedTerm> {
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
    let _ = sched.run_one(); // Claim the selected resident home before ingress.
    let tracer_pid = sched.test_admit_resident(SpawnOpts::default());
    let vm = sched.vm_registries();
    assert!(
        vm.system_seq_tracer
            .write()
            .expect("seq tracer registry")
            .replace(tracer_pid.clone())
            .is_none()
    );

    let arrived = dreamvm_resources::OwnedSeqTraceToken::new(
        OwnedTerm::portable_small(77).expect("label"),
        4,
        5,
        false,
        true,
        false,
        false,
        false,
        false,
        None,
    );
    deliver_token_message(
        &mut sched,
        &native_pid,
        1,
        dreamvm_resources::StagedToken::Install(arrived),
    );
    let installed = observe_seq_token(&mut sched, &native_pid);
    assert_eq!(installed, Some((77, (4, 5))), "exact arrived native token");

    let events = take_messages(&mut sched, &tracer_pid);
    let event = events
        .iter()
        .find(|event| {
            matches!(&event, Term::Tuple(top)
                if top.len() >= 3
                    && matches!(&top[0], Term::Atom(a)
                        if a.as_str() == "seq_trace")
                    && matches!(&top[1], Term::SmallInteger(77)))
        })
        .unwrap_or_else(|| panic!("native seq receive event missing: {events:?}"));
    let Term::Tuple(top) = &event else {
        unreachable!()
    };
    let Term::Tuple(info) = &top[2] else {
        panic!("seq receive info is not a tuple: {event:?}")
    };
    let Term::Tuple(serial) = &info[1] else {
        panic!("seq receive serial is not a tuple: {event:?}")
    };
    assert!(
        matches!(&serial[0], Term::SmallInteger(4)) && matches!(&serial[1], Term::SmallInteger(5)),
        "event and installed token must use the exact arrived snapshot: {event:?}"
    );

    deliver_token_message(
        &mut sched,
        &native_pid,
        9,
        dreamvm_resources::StagedToken::Preserve,
    );
    let preserved = observe_seq_token(&mut sched, &native_pid);
    assert_eq!(
        preserved,
        Some((77, (4, 5))),
        "undefined preserves native token"
    );
    deliver_token_message(
        &mut sched,
        &native_pid,
        2,
        dreamvm_resources::StagedToken::Reset,
    );
    let cleared = observe_seq_token(&mut sched, &native_pid);
    assert_eq!(cleared, None, "explicit reset clears native token");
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
    on_beam_stack(
        "spawn_trace_event_emitted",
        spawn_trace_event_emitted_on_beam_stack,
    );
}

fn spawn_trace_event_emitted_on_beam_stack() {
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
    register_tracee(
        &mut sched,
        &spawner_pid,
        &tracer_pid,
        trace_flags::TRACE_PROCS,
    );
    // trace_flags synced at slot entry.

    // Drive the spawner to exit; it will also drain the child's single slot.
    // The tracer collects the spawn event.
    let events = drive_until_target_exit_messages(&mut sched, &spawner_pid, &tracer_pid, 5_000);
    let msg = events
        .iter()
        .find(|event| {
            matches!(event,
        Term::Tuple(fields) if fields.len() >= 3
            && matches!(&fields[2], Term::Atom(tag) if tag.as_str() == "spawn"))
        })
        .unwrap_or_else(|| panic!("spawn trace absent from ordered events: {events:?}"));

    // Shape: {trace, Parent, spawn, Child, {M, F, Args}}
    if let Term::Tuple(elems) = &msg {
        assert_eq!(elems.len(), 5, "trace tuple must have 5 elements");
        assert!(
            matches!(&elems[0], Term::Atom(a) if a.as_str() == "trace"),
            "first element must be 'trace'"
        );
        assert!(
            matches!(&elems[2], Term::Atom(a) if a.as_str() == "spawn"),
            "third element must be 'spawn'"
        );
        // elems[3] is the child pid.
        assert!(
            matches!(&elems[3], Term::Pid(_)),
            "fourth element must be a pid (child)"
        );
        // elems[4] is {M, F, Args}
        assert!(
            matches!(&elems[4], Term::Tuple(t) if t.len() == 3),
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
    on_beam_stack(
        "exit_trace_event_emitted",
        exit_trace_event_emitted_on_beam_stack,
    );
}

fn exit_trace_event_emitted_on_beam_stack() {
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
    register_tracee(
        &mut sched,
        &target_pid,
        &tracer_pid,
        trace_flags::TRACE_PROCS,
    );
    // Note: trace_flags are synced from the PCB to task.interp.trace_flags
    // at the START of each scheduler slot, no explicit sync needed here.

    let result = drive_until_target_exit(&mut sched, &target_pid, &tracer_pid, 5_000);
    let msg = result.expect("tracer must receive exit event");

    // Shape: {trace, Pid, exit, Reason}
    if let Term::Tuple(elems) = &msg {
        assert_eq!(elems.len(), 4, "trace tuple must have 4 elements");
        assert!(
            matches!(&elems[2], Term::Atom(a) if a.as_str() == "exit"),
            "third element must be 'exit'"
        );
        assert!(
            matches!(&elems[3], Term::Atom(a) if a.as_str() == "normal"),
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
/// messages. We verify that at least one of the two gc events lands, the
/// tracer takes the first one (gc_major_start).
#[test]
fn gc_trace_event_emitted() {
    on_beam_stack(
        "gc_trace_event_emitted",
        gc_trace_event_emitted_on_beam_stack,
    );
}

fn gc_trace_event_emitted_on_beam_stack() {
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
    register_tracee(&mut sched, &target_pid, &tracer_pid, trace_flags::TRACE_GC);
    // Note: trace_flags are synced from the PCB to task.interp.trace_flags
    // at the START of each scheduler slot, no explicit sync needed here.

    let result = drive_until_target_exit(&mut sched, &target_pid, &tracer_pid, 5_000);
    let msg = result.expect("tracer must receive gc trace event");

    // Shape: {trace, Pid, gc_major_start | gc_major_end, Info}
    if let Term::Tuple(elems) = &msg {
        assert_eq!(elems.len(), 4, "trace tuple must have 4 elements");
        assert!(
            matches!(&elems[0], Term::Atom(a) if a.as_str() == "trace"),
            "first element must be 'trace'"
        );
        let tag = match &elems[2] {
            Term::Atom(a) => a.as_str().to_string(),
            _ => panic!("third element must be an atom tag"),
        };
        assert!(
            tag == "gc_major_start" || tag == "gc_major_end",
            "tag must be gc_major_start or gc_major_end, got {tag}"
        );
        // Info is a 12-key proplist matching OTP 29.0.5 (wordsize, heap_size,
        // old_heap_block_size, etc., see emit_gc_event for the full key list).
        assert!(
            matches!(&elems[3], Term::List { .. } | Term::Nil),
            "fourth element must be a list (proplist)"
        );
    } else {
        panic!("expected trace tuple, got {msg:?}");
    }
}

/// A fullsweep limit chooses an already-needed collection's kind; it does not
/// request collection (OTP erl_gc.h:132 and erl_gc.c:800).
#[test]
fn fullsweep_after_zero_does_not_request_gc_without_pressure() {
    on_beam_stack(
        "fullsweep_after_zero_does_not_request_gc_without_pressure",
        fullsweep_after_zero_does_not_request_gc_without_pressure_on_beam_stack,
    );
}

fn fullsweep_after_zero_does_not_request_gc_without_pressure_on_beam_stack() {
    let otp = dreamvm_test_toolchain::OtpInstallation::discover()
        .expect("pinned OTP is required for the GC-desire differential");
    let fixture = dreamvm_test_fixtures::fixture_path("trace_events");
    let eval = format!(
        "{{module,trace_events}}=code:load_abs(\"{}\"), \
         {{P,R}}=spawn_opt(fun()->receive go->trace_events:do_nothing_exit() end end, \
             [monitor,{{fullsweep_after,0}},{{min_heap_size,4096}}]), \
         1=erlang:trace(P,true,[garbage_collection]), P!go, \
         receive {{'DOWN',R,process,P,normal}}->ok \
             after 2000->error(down_timeout) end, \
         receive Event->error({{unexpected_gc_event,Event}}) \
             after 50->io:format(\"no_gc_events~n\") end, halt().",
        fixture.with_extension("").display(),
    );
    let output = std::process::Command::new("timeout")
        .args(["--kill-after=1s", "5s"])
        .arg(otp.root().join("bin/erl"))
        .args(["+S", "2", "-noshell", "-eval"])
        .arg(eval)
        .output()
        .expect("run bounded pinned OTP GC-desire oracle");
    assert!(
        output.status.success(),
        "pinned OTP GC-desire oracle failed: {}",
        String::from_utf8_lossy(&output.stderr),
    );
    assert_eq!(output.stdout, b"no_gc_events\n");
    let (mut sched, module) = build_sched_with_trace_events();
    let tracer_pid = sched.test_admit_resident(SpawnOpts::default());
    let function = sched.atom_table().intern("do_nothing_exit").unwrap();
    let target_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts {
            min_heap_size: Some(4_096),
            fullsweep_after: Some(0),
            ..SpawnOpts::default()
        },
    );
    sched
        .test_with_resident_mut_preserving_membership(&target_pid, |process| {
            process.flags.trace_flags |= trace_flags::TRACE_GC;
            process.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("target exists before first schedule");
    register_tracee(&mut sched, &target_pid, &tracer_pid, trace_flags::TRACE_GC);
    let mut exited = false;
    for _ in 0..5_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == target_pid => {
                exited = true;
                break;
            }
            RunResult::Exception(pid, error) if pid == target_pid => {
                panic!("allocation-free target raised: {error:?}");
            }
            _ => {}
        }
    }
    assert!(
        exited,
        "allocation-free target must exit within its slot bound"
    );
    assert_eq!(take_messages(&mut sched, &tracer_pid), Vec::<Term>::new());
}

/// F5 fix: the gc start event must arrive in the tracer mailbox BEFORE the end
/// event, i.e. start is emitted before the sweep runs, end after.
///
/// OTP authority: `erl_trace.c:1439`, `trace_gc(p, am_gc_major_start, ...)`
/// precedes the GC call; `am_gc_major_end` follows it.
///
/// Strategy: spawn a raw (never-scheduled) tracer process whose mailbox
/// accumulates messages without consuming them, enable TRACE_GC on the target,
/// run `do_gc/0`, then inspect the tracer mailbox directly. `do_gc/0` calls
/// `erlang:garbage_collect/0`, a full sweep, so the first message must be
/// `gc_major_start` and the second `gc_major_end`.
#[test]
fn gc_trace_start_emitted_before_end() {
    on_beam_stack(
        "gc_trace_start_emitted_before_end",
        gc_trace_start_emitted_before_end_on_beam_stack,
    );
}

fn gc_trace_start_emitted_before_end_on_beam_stack() {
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
    register_tracee(&mut sched, &target_pid, &tracer_pid, trace_flags::TRACE_GC);

    // Drive until the target exits. The tracer is never scheduled, its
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
    let messages = take_messages(&mut sched, &tracer_pid);

    // Must have received at least gc_minor_start + gc_minor_end.
    assert!(
        messages.len() >= 2,
        "expected at least 2 GC trace messages, got {}",
        messages.len()
    );

    // Extract the tag atom from a `{trace, Pid, Tag, Info}` tuple.
    fn tag(msg: &Term) -> String {
        if let Term::Tuple(elems) = &msg
            && let Term::Atom(a) = &elems[2]
        {
            return a.as_str().to_string();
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
/// breakpoint, NOT for every return while the process merely has the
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
    on_beam_stack(
        "return_to_trace_event_emitted",
        return_to_trace_event_emitted_on_beam_stack,
    );
}

fn return_to_trace_event_emitted_on_beam_stack() {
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
            args: vec![
                OwnedTerm::portable_small(3).expect("small fixture argument"),
                OwnedTerm::portable_small(4).expect("small fixture argument"),
            ],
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

    let messages = take_messages(&mut sched, &tracer_pid);

    // Partition into `call` (for add/2) and `return_to` (to call_add/2) events.
    let event_kind = |m: &Term| -> Option<String> {
        if let Term::Tuple(elems) = &m
            && elems.len() >= 3
            && let Term::Atom(a) = &elems[2]
        {
            return Some(a.as_str().to_string());
        }
        None
    };
    let return_tos: Vec<&Term> = messages
        .iter()
        .filter(|m| event_kind(m).as_deref() == Some("return_to"))
        .collect();

    // `add/2` is called twice (both non-tail), so it returns to `call_add/2`
    // twice, two `return_to` events. The exact count is bytecode-determined;
    // the load-bearing invariant is that EVERY `return_to` targets the locally
    // -breakpointed callee's caller, `call_add/2`, and none targets an untraced
    // frame's caller (the over-emission bug this guards against).
    assert!(
        !return_tos.is_empty(),
        "tracer must receive at least one return_to event; got {messages:?}"
    );
    for rt in &return_tos {
        let Term::Tuple(elems) = &rt else {
            panic!("return_to event must be a tuple; got {rt:?}");
        };
        assert_eq!(
            elems.len(),
            4,
            "return_to tuple must have 4 elements: {rt:?}"
        );
        let Term::Tuple(mfa) = &elems[3] else {
            panic!("return_to element 4 must be {{M,F,A}}; got {:?}", elems[3]);
        };
        assert_eq!(mfa.len(), 3, "return_to MFA must be a 3-tuple: {rt:?}");
        assert!(
            matches!(&mfa[0], Term::Atom(a) if a.as_str() == "trace_events"),
            "return_to MFA module must be trace_events; got {:?}",
            mfa[0]
        );
        assert!(
            matches!(&mfa[1], Term::Atom(a) if a.as_str() == "call_add"),
            "return_to must report the CALLER call_add/2, not the returned-from \
             frame or an untraced frame; got {:?}",
            mfa[1]
        );
        assert!(
            matches!(&mfa[2], Term::SmallInteger(2)),
            "return_to caller arity must be 2; got {:?}",
            mfa[2]
        );
    }
}

/// A stacked chain of locally-traced TAIL calls collapses to a SINGLE
/// `return_to`, matching OTP 29, not one `return_to` per stacked frame.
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
/// `run_chain/1`, the over-emission this test guards against. See the
/// `tail_chain_has_return_to` collapse gate in `dreamvm-interp`.
#[test]
fn stacked_tail_return_to_collapses_to_one() {
    on_beam_stack(
        "stacked_tail_return_to_collapses_to_one",
        stacked_tail_return_to_collapses_to_one_on_beam_stack,
    );
}

fn stacked_tail_return_to_collapses_to_one_on_beam_stack() {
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
            args: vec![OwnedTerm::portable_small(10).expect("small fixture argument")],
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

    let messages = take_messages(&mut sched, &tracer_pid);

    let event_kind = |m: &Term| -> Option<String> {
        if let Term::Tuple(elems) = &m
            && elems.len() >= 3
            && let Term::Atom(a) = &elems[2]
        {
            return Some(a.as_str().to_string());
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
         got {}, {messages:?}",
        return_tos.len()
    );

    // The single return_to reports the shared caller `{trace_events, run_chain, 1}`.
    let rt = return_tos[0];
    let Term::Tuple(elems) = &rt else {
        panic!("return_to event must be a tuple; got {rt:?}");
    };
    assert_eq!(
        elems.len(),
        4,
        "return_to tuple must have 4 elements: {rt:?}"
    );
    let Term::Tuple(mfa) = &elems[3] else {
        panic!("return_to element 4 must be {{M,F,A}}; got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3, "return_to MFA must be a 3-tuple: {rt:?}");
    assert!(
        matches!(&mfa[0], Term::Atom(a) if a.as_str() == "trace_events"),
        "return_to MFA module must be trace_events; got {:?}",
        mfa[0]
    );
    assert!(
        matches!(&mfa[1], Term::Atom(a) if a.as_str() == "run_chain"),
        "collapsed return_to must report the shared caller run_chain/1; got {:?}",
        mfa[1]
    );
    assert!(
        matches!(&mfa[2], Term::SmallInteger(1)),
        "return_to caller arity must be 1; got {:?}",
        mfa[2]
    );
}

fn take_messages(scheduler: &mut Scheduler, tracer: &dreamvm_term::Pid) -> Vec<erly_etf::Term> {
    assert!(
        scheduler.test_with_resident_ops(|residents| residents.reset_receive_save(tracer)),
        "reset tracer selective receive cursor"
    );
    let mut messages = Vec::new();
    for _ in 0..50_000 {
        match scheduler.test_take_mailbox_message(tracer) {
            Ok(Some(message)) => {
                messages.push(owned_to_etf(message).expect("portable trace event"))
            }
            Ok(None) => return messages,
            Err(dreamvm_sched::SelectedFileDeviceMailboxTakeFailure::Source(
                dreamvm_process::ResidentNativeMailboxTakeFailure::Pending { .. },
            )) => {}
            Err(failure) => panic!("tracer mailbox take failed: {failure:?}"),
        }
    }
    panic!("tracer mailbox detach exceeded existing trace scheduler budget");
}
fn owned_pid(scheduler: &mut Scheduler, identity: dreamvm_term::Pid) -> OwnedTerm {
    let coroutine = dreamvm_fiber::TestCoroutine::new(move |_yielder, ()| {
        dreamvm_error::TrapCompletion::Resume(dreamvm_error::resume::return_build(move |builder| {
            let value = builder.pid(identity)?;
            builder.select_result(value)
        }))
    });
    let pid = dreamvm_sched::fiber::spawn_fiber(
        scheduler,
        dreamvm_fiber::FiberFuture::new(coroutine, "trace-pid-input".to_owned()),
    );
    for _ in 0..2_000 {
        match scheduler.run_one() {
            RunResult::Exited(exited, dreamvm_sched::SchedulerExitReason::Normal, value)
                if exited == pid =>
            {
                return value;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("PID input producer raised: {error:?}")
            }
            _ => {}
        }
    }
    panic!("PID input producer did not complete");
}

fn deliver_token_message(
    scheduler: &mut Scheduler,
    target: &dreamvm_term::Pid,
    value: i64,
    token: dreamvm_resources::StagedToken,
) {
    scheduler
        .dist_inbox_sender()
        .push(dreamvm_resources::DistEvent::Send {
            to: target.clone(),
            message: dreamvm_resources::OwnedMessageEnvelope::new(
                OwnedTerm::portable_small(value).expect("native fixture message"),
                token,
                false,
                dreamvm_resources::SelectedMessageFrom::Atom(erly_symbols::Atom::known(
                    "peer@host",
                )),
            ),
        });
    scheduler.wake_for_signal(target.clone());
    for _ in 0..100 {
        match scheduler.run_one() {
            RunResult::Exited(exited, reason, value) if &exited == target => panic!(
                "native token recipient exited during delivery: {reason:?}, {:?}",
                owned_to_etf(value)
            ),
            RunResult::Exception(
                exited,
                dreamvm_sched::InterpError::OwnedUncaughtException(exception),
            ) if &exited == target => {
                let (class, _, reason, stacktrace) = exception.into_parts();
                panic!(
                    "native token recipient raised {class:?}: {:?}, stacktrace {:?}",
                    owned_to_etf(reason),
                    owned_to_etf(stacktrace)
                );
            }
            RunResult::Exception(exited, error) if &exited == target => {
                panic!("native token recipient failed: {error:?}")
            }
            _ => {}
        }
    }
    assert!(
        scheduler
            .test_with_resident(target, |process| process.status.clone())
            .is_some(),
        "native token recipient retired before observation"
    );
}

fn observe_seq_token(
    scheduler: &mut Scheduler,
    target: &dreamvm_term::Pid,
) -> Option<(i64, (i64, i64))> {
    scheduler
        .test_with_rust_host_term_scope(target, |process, scope| {
            let snapshot = process
                .selected_seq_trace_snapshot(scope)
                .expect("token source belongs to exact host")
                .expect("token label is pinnable");
            snapshot.map(|(label, metadata)| {
                let nil = scope.nil();
                let label = scope
                    .with_pinned_term_ref_pair(&label, nil, |label, _| label.as_small())
                    .expect("qualified token label projects")
                    .expect("fixture label is small");
                (label, metadata.selected_serial_pair())
            })
        })
        .expect("native token observation restores exact host owner")
}

fn register_tracee(
    scheduler: &mut Scheduler,
    target: &dreamvm_term::Pid,
    tracer: &dreamvm_term::Pid,
    flags: u32,
) {
    let vm = scheduler.vm_registries();
    let mut sessions = vm.trace.write().expect("trace sessions");
    let reservation = sessions
        .reserve_selected_tracee(0, 1)
        .expect("reserve selected tracee");
    drop(
        sessions
            .publish_selected_tracee(
                &reservation,
                target.clone(),
                dreamvm_trace::registry::SelectedTraceePublication::Set {
                    flags,
                    association: dreamvm_trace::registry::SelectedTraceeAssociation::Direct(
                        dreamvm_trace::registry::SelectedTraceDestination::Process(tracer.clone()),
                    ),
                },
            )
            .expect("publish selected tracee"),
    );
}
