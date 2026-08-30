//! v0.8 A5: the native selective-receive (`NativeOutcome::AwaitMailbox`) seam.
//!
//! These tests drive the *real* scheduler: a process calls a test BIF that
//! returns `NativeOutcome::AwaitMailbox`, parks on the native selective receive,
//! and is resumed by each arrival class. The cross-arrival regression covers
//! the contract in `docs/design/native/native-boundary-substrate.md`: a mailbox-await park is
//! resumed by (a) a monitor DOWN carrying a watched ref, (b) a link EXIT (the
//! A2 interrupt / signal-drain path), (c) its own `AwaitTimeout` firing, and (d)
//! a plain send whose term carries a watched ref -- all four must resolve or
//! propagate, never wedge.
//!
//! The await is a STATE on the process (not a boxed future), resolved at slot
//! entry; a spurious arrival wake re-parks `TrapWaiting`. Ref-equality at fixed
//! tuple positions only -- no user predicates in the scheduler inbox path.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::{BifFn, BifTable};
use dreamvm_error::{MailboxAwait, NativeOutcome};
use dreamvm_ir::{DreamModule, ExtFunc, FunctionIr, Instruction, Label, PortableModuleAtomImage};
use dreamvm_process::{ExitReason, ProcessStatus, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{AtomIndex, Ref as DreamRef, ReprView, Term};

/// The test await BIF: `test_await:await/3(Ref1, Ref2, Deadline)`.
///
/// Watches the ref args (a `nil`/non-ref arg is skipped -- so a single-ref await
/// passes `Ref2 = nil`). `Deadline` is an integer relative timeout in ms, or any
/// non-integer (e.g. the atom `infinity`) for no deadline.
fn await_bif(args: &[Term]) -> NativeOutcome {
    let refs: Vec<dreamvm_term::Ref> = args
        .iter()
        .take(2)
        .filter_map(|a| match a.view() {
            ReprView::Ref(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let deadline_ms = match args.get(2).map(|t| t.view()) {
        Some(ReprView::Int(ms)) if ms >= 0 => Some(ms as u64),
        _ => None,
    };
    NativeOutcome::AwaitMailbox(MailboxAwait::new(refs, deadline_ms))
}

fn bif_table() -> BifTable {
    let mut table = BifTable::new();
    table.extend_entries(std::iter::once(dreamvm_error::BifRegistration::manual(
        "test_await",
        "await",
        3u32,
        1u32,
        await_bif as BifFn,
        dreamvm_error::BifCostMetadata::legacy(),
        env!("CARGO_PKG_NAME"),
        module_path!(),
    )));
    table
}

/// A process that calls `test_await:await/3(X0, X1, X2)` and returns its result,
/// so the process's EXIT VALUE is the await's resolution
/// (`{ok, Msg}` | `timeout` | `interrupted`).
fn await_module(atom_table: &AtomTable) -> (DreamModule, AtomIndex) {
    let module_atom: erly_symbols::Atom = "await_proc".parse().unwrap();
    let function_atom: erly_symbols::Atom = "run".parse().unwrap();
    let callee_module_atom: erly_symbols::Atom = "test_await".parse().unwrap();
    let callee_function_atom: erly_symbols::Atom = "await".parse().unwrap();
    let atom_image = PortableModuleAtomImage::deduplicated([
        module_atom.clone(),
        function_atom.clone(),
        callee_module_atom.clone(),
        callee_function_atom.clone(),
    ])
    .unwrap();
    let name_idx = atom_image.locus_of(&module_atom).unwrap();
    let function_locus = atom_image.locus_of(&function_atom).unwrap();
    let callee_mod = atom_image.locus_of(&callee_module_atom).unwrap();
    let callee_fun = atom_image.locus_of(&callee_function_atom).unwrap();
    let fun_idx = atom_table.intern("run").unwrap();
    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::CallExt {
            arity: 3,
            dest: ExtFunc {
                module: callee_mod,
                function: callee_fun,
                arity: 3,
                bif_slot: None,
            },
        },
        Instruction::Return,
    ];
    let mut label_offsets = dreamvm_ir::LabelOffsets::new();
    label_offsets.insert(Label(1), 0);
    let module = DreamModule::with_defaults(
        atom_image,
        name_idx,
        vec![FunctionIr {
            name: function_locus,
            arity: 3,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    (module, fun_idx)
}

fn atom(s: &[u8]) -> Term {
    Term::atom(erly_symbols::Atom::from_utf8(s).expect("atom"))
}

fn mint_ref(sched: &Scheduler, n: u32) -> DreamRef {
    sched
        .vm_identity_domain()
        .mint_ref([n, 0, 0])
        .expect("the reference fits this scheduler VM")
}

fn ref_term(r: &DreamRef) -> Term {
    Term::reference(r.clone())
}

/// Spawn an awaiting process watching `[ref1, ref2]` (`ref2` may be `nil`) with
/// `deadline` (a `Term`: an int ms or the atom `infinity`), and drive it to the
/// `TrapWaiting` park. Returns the scheduler and the parked pid.
fn spawn_awaiting(
    ref1_n: u32,
    ref2_n: Option<u32>,
    deadline: Term,
) -> (Scheduler, dreamvm_term::Pid, DreamRef, Option<DreamRef>) {
    let mut sched = Scheduler::new(AtomTable::default(), bif_table());
    let ref1 = mint_ref(&sched, ref1_n);
    let ref2 = ref2_n.map(|n| mint_ref(&sched, n));
    let atoms = AtomTable::default();
    let (module, fun) = await_module(&atoms);
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("await fixture activates");
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: fun,
            args: vec![
                ref_term(&ref1),
                ref2.as_ref().map_or_else(Term::nil, ref_term),
                deadline,
            ],
        },
        SpawnOpts::default(),
    );
    for _ in 0..10 {
        if sched.test_with_resident(&pid, |p| p.status.clone()) == Some(ProcessStatus::TrapWaiting)
        {
            break;
        }
        sched.run_one();
    }
    assert_eq!(
        sched.test_with_resident(&pid, |p| p.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "the awaiting process must be TrapWaiting-parked before the test proceeds"
    );
    assert!(
        sched
            .test_with_resident(&pid, |p| p.trap_wants_mailbox && p.mailbox_await.is_some())
            .unwrap_or(false),
        "a mailbox-await park must set trap_wants_mailbox + install mailbox_await"
    );
    (sched, pid, ref1, ref2)
}

/// Drive up to `slots` slots, returning the exit value of `pid` when it exits.
fn drive_until_exit(
    sched: &mut Scheduler,
    pid: &dreamvm_term::Pid,
    slots: usize,
) -> Option<(ExitReason, Term)> {
    for _ in 0..slots {
        match sched.run_one() {
            RunResult::Exited(p, reason, val) if &p == pid => return Some((reason, val)),
            RunResult::Drained => std::thread::sleep(std::time::Duration::from_millis(2)),
            _ => {}
        }
    }
    None
}

fn assert_ok_tuple_carrying(result: &Term, expect_ref: &DreamRef) {
    match result.view() {
        ReprView::Tuple(t) if t.len() == 2 => {
            assert!(
                matches!(t[0].view(), ReprView::Atom(a) if a.atom().as_str() == "ok"),
                "expected {{ok, Msg}}, got {result:?}"
            );
            // Msg is a tuple carrying `expect_ref` at element 0 (reply) or 1 (down/timeout).
            let ReprView::Tuple(msg) = t[1].view() else {
                panic!("ok payload not a tuple: {result:?}");
            };
            let carries = msg
                .iter()
                .any(|e| matches!(e.view(), ReprView::Ref(r) if r == expect_ref));
            assert!(carries, "ok Msg must carry the watched ref: {result:?}");
        }
        other => panic!("expected {{ok, Msg}}, got {other:?}"),
    }
}

// -- (d) plain send whose term carries a watched ref --------------------------

#[test]
fn plain_send_of_watched_reply_resolves_the_await() {
    let (mut sched, pid, reply_ref, _) = spawn_awaiting(1, None, atom(b"infinity"));

    // `{Ref, Reply}` -- the gen_call reply shape (ref at element 0).
    let msg = Term::tuple(vec![ref_term(&reply_ref), atom(b"pong")]);
    assert!(
        sched.test_with_resident_ops(|residents| residents.deliver_routed(&pid, msg)),
        "send to a live parked process must succeed"
    );
    let (reason, val) =
        drive_until_exit(&mut sched, &pid, 200).expect("await must resolve on the watched send");
    assert_eq!(reason, ExitReason::Normal);
    assert_ok_tuple_carrying(&val, &reply_ref);
}

/// A native mailbox-await removal retains the matched entry's seq-trace token
/// and emits the receive event before the awaiting process resumes.
#[test]
fn watched_reply_applies_seq_trace_receive_semantics() {
    use std::sync::{Mutex, OnceLock};

    use dreamvm_process::{MsgToken, SeqTraceToken};

    static SEQ_TRACE_GUARD: OnceLock<Mutex<()>> = OnceLock::new();
    let _guard = SEQ_TRACE_GUARD
        .get_or_init(|| Mutex::new(()))
        .lock()
        .expect("seq trace guard");

    let (mut sched, pid, watched, _) = spawn_awaiting(101, None, atom(b"infinity"));
    let tracer = sched.test_admit_resident(SpawnOpts::default());
    let vm = sched.vm_registries();
    let previous = vm
        .system_seq_tracer
        .write()
        .expect("seq tracer registry")
        .replace(tracer.clone());
    assert!(
        previous.is_none(),
        "test starts without a system seq tracer: {previous:?}"
    );

    // Put an unmatched token-bearing entry first. The selective receive must
    // apply the token attached to the MATCHED second entry, not the queue head.
    let leading_token = SeqTraceToken {
        label: Term::int(11),
        serial_prev: 0,
        serial_curr: 1,
        recv: true,
        sender: Some(tracer.clone()),
        ..SeqTraceToken::default()
    };
    assert_eq!(
        sched.test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_msg_token(
                atom(b"not_the_watched_reply"),
                MsgToken::Token(Box::new(leading_token)),
            );
        }),
        Some(())
    );

    let reply = Term::tuple(vec![ref_term(&watched), atom(b"pong")]);
    let token = SeqTraceToken {
        label: Term::int(91),
        serial_prev: 2,
        serial_curr: 3,
        recv: true,
        sender: Some(tracer.clone()),
        ..SeqTraceToken::default()
    };
    assert_eq!(
        sched.test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_msg_token(reply, MsgToken::Token(Box::new(token)));
        }),
        Some(())
    );
    // The low-level token-aware enqueue deliberately does not own scheduler
    // wakeup policy. A trailing ordinary delivery flips the parked process
    // runnable; it is unmatched and remains behind the watched reply.
    assert!(
        sched.test_with_resident_ops(|residents| residents.deliver_routed(&pid, atom(b"wake")))
    );

    let (_reason, result) = drive_until_exit(&mut sched, &pid, 100)
        .expect("awaiting process must resume from watched reply");
    assert_ok_tuple_carrying(&result, &watched);

    let events = sched
        .test_with_resident(&tracer, |process| process.inbox.peek_all())
        .expect("tracer exists");
    assert!(
        events.iter().any(|event| {
            matches!(event.view(), ReprView::Tuple(top)
            if top.len() >= 3
                && matches!(top[0].view(), ReprView::Atom(a)
                    if a.atom().as_str() == "seq_trace")
                && matches!(top[1].view(), ReprView::Int(91))
                && matches!(top[2].view(), ReprView::Tuple(info)
                    if matches!(info[0].view(), ReprView::Atom(a)
                        if a.atom().as_str() == "receive")))
        }),
        "native await seq-trace receive event missing: {events:?}"
    );

    *vm.system_seq_tracer.write().expect("seq tracer registry") = None;
}

/// An unrelated message (no watched ref) must NOT resolve the await: the process
/// re-parks `TrapWaiting` (a spurious wake), the message is buffered, and a later
/// WATCHED message resolves it.
#[test]
fn unwatched_message_does_not_resolve_reparks() {
    let (mut sched, pid, reply_ref, _) = spawn_awaiting(2, None, atom(b"infinity"));

    // An unrelated `{OtherRef, Reply}` -- a non-watched ref.
    let other = mint_ref(&sched, 99);
    let unrelated = Term::tuple(vec![ref_term(&other), atom(b"nope")]);
    assert!(
        sched.test_with_resident_ops(|residents| {
            residents.deliver_routed(&pid, unrelated.clone())
        })
    );

    // Drive several slots: the process must STAY parked (spurious-wake re-park).
    for _ in 0..20 {
        if let RunResult::Exited(p, _, val) = sched.run_one()
            && p == pid
        {
            panic!("await resolved on an unwatched message with {val:?}");
        }
    }
    assert_eq!(
        sched.test_with_resident(&pid, |p| p.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "an unwatched message must re-park the await, not resolve it"
    );
    assert!(
        sched
            .test_with_resident(&pid, |p| p.inbox.peek_all().contains(&unrelated))
            .unwrap_or(false),
        "the unwatched message must be buffered, not consumed"
    );

    // Now the watched reply resolves it.
    let msg = Term::tuple(vec![ref_term(&reply_ref), atom(b"pong")]);
    assert!(sched.test_with_resident_ops(|residents| residents.deliver_routed(&pid, msg)));
    let (_, val) = drive_until_exit(&mut sched, &pid, 200).expect("watched send must resolve");
    assert_ok_tuple_carrying(&val, &reply_ref);
}

// -- (a) monitor DOWN carrying a watched ref ----------------------------------

#[test]
fn monitor_down_of_watched_ref_resolves_the_await() {
    // The await watches the monitor ref (`Ref2`); `Ref1` is an unrelated reply ref.
    let (mut sched, pid, _, mref) = spawn_awaiting(7, Some(42), atom(b"infinity"));
    let mref = mref.expect("the second watched reference was requested");

    let victim = sched.test_admit_resident(SpawnOpts::default());
    sched
        .test_with_resident_ops(|residents| residents.monitor(&pid, &victim, mref.clone()))
        .expect("monitor must register");
    // Kill the victim: a DOWN signal lands in the awaiter's signal queue.
    sched.terminate_process(&victim, ExitReason::Abnormal(atom(b"boom")));

    let (reason, val) =
        drive_until_exit(&mut sched, &pid, 200).expect("await must resolve on the monitor DOWN");
    assert_eq!(reason, ExitReason::Normal);
    // `{'DOWN', mref, process, victim, boom}` matched at element 1.
    assert_ok_tuple_carrying(&val, &mref);
}

// -- (c) the await's own AwaitTimeout firing ----------------------------------

#[test]
fn await_timeout_resolves_with_timeout() {
    let (mut sched, pid, _, _) = spawn_awaiting(3, None, Term::from(20i64));
    // No message arrives; the AwaitTimeout wheel entry fires and resolves `timeout`.
    let (reason, val) =
        drive_until_exit(&mut sched, &pid, 500).expect("await must resolve on its timeout");
    assert_eq!(reason, ExitReason::Normal);
    assert!(
        matches!(val.view(), ReprView::Atom(a) if a.atom().as_str() == "timeout"),
        "a fired deadline resolves with the atom `timeout`, got {val:?}"
    );
}

/// The first await scan runs immediately and normally finds no message. That
/// re-park must retain the active module as well as the instruction offset.
/// Otherwise a process whose entry module called into another module resumes
/// the offset against its entry module when the deadline fires.
#[test]
fn unresolved_await_resumes_in_the_module_that_issued_the_await() {
    let atoms = AtomTable::default();
    let run = atoms.intern("run").unwrap();
    let entry_atom: erly_symbols::Atom = "await_entry".parse().unwrap();
    let target_atom: erly_symbols::Atom = "await_target".parse().unwrap();
    let run_atom: erly_symbols::Atom = "run".parse().unwrap();
    let await_module_atom: erly_symbols::Atom = "test_await".parse().unwrap();
    let await_function_atom: erly_symbols::Atom = "await".parse().unwrap();

    let entry_atoms = PortableModuleAtomImage::deduplicated([
        entry_atom.clone(),
        target_atom.clone(),
        run_atom.clone(),
    ])
    .unwrap();
    let entry_name = entry_atoms.locus_of(&entry_atom).unwrap();
    let entry_run = entry_atoms.locus_of(&run_atom).unwrap();
    let entry_target = entry_atoms.locus_of(&target_atom).unwrap();

    let mut entry_offsets = dreamvm_ir::LabelOffsets::new();
    entry_offsets.insert(Label(1), 0);
    let entry = DreamModule::with_defaults(
        entry_atoms,
        entry_name,
        vec![FunctionIr {
            name: entry_run,
            arity: 3,
            entry: Label(1),
        }],
        vec![
            Instruction::Label { n: 1 },
            Instruction::CallExt {
                arity: 3,
                dest: ExtFunc {
                    module: entry_target,
                    function: entry_run,
                    arity: 3,
                    bif_slot: None,
                },
            },
            Instruction::Return,
        ],
        entry_offsets,
    );

    // Put the awaiting call at a deliberately different offset from the entry
    // module. Resuming offset 4 against `entry` is out of range; resuming it
    // against `target` executes Return and yields the timeout atom.
    let mut target_offsets = dreamvm_ir::LabelOffsets::new();
    target_offsets.insert(Label(1), 0);
    let target_atoms = PortableModuleAtomImage::deduplicated([
        target_atom.clone(),
        run_atom.clone(),
        await_module_atom.clone(),
        await_function_atom.clone(),
    ])
    .unwrap();
    let target_name = target_atoms.locus_of(&target_atom).unwrap();
    let target_run = target_atoms.locus_of(&run_atom).unwrap();
    let await_mod = target_atoms.locus_of(&await_module_atom).unwrap();
    let await_fun = target_atoms.locus_of(&await_function_atom).unwrap();
    let target = DreamModule::with_defaults(
        target_atoms,
        target_name,
        vec![FunctionIr {
            name: target_run,
            arity: 3,
            entry: Label(1),
        }],
        vec![
            Instruction::Label { n: 1 },
            Instruction::Label { n: 2 },
            Instruction::Label { n: 3 },
            Instruction::CallExt {
                arity: 3,
                dest: ExtFunc {
                    module: await_mod,
                    function: await_fun,
                    arity: 3,
                    bif_slot: None,
                },
            },
            Instruction::Return,
        ],
        target_offsets,
    );

    let mut sched = Scheduler::new(AtomTable::default(), bif_table());
    sched
        .activate_portable_module(Arc::new(target))
        .expect("await target fixture activates");
    let entry = sched
        .activate_portable_module(Arc::new(entry))
        .expect("await entry fixture activates");
    let watched = mint_ref(&sched, 31);
    let pid = sched.spawn_activated_module(
        entry,
        EntryPoint {
            function: run,
            args: vec![ref_term(&watched), atom(b"nil"), atom(b"infinity")],
        },
        SpawnOpts::default(),
    );

    // Force the immediate scan to miss and take the repaired re-park branch.
    // An infinite deadline keeps this deterministic even on a loaded host.
    for _ in 0..10 {
        sched.run_one();
        if sched.test_with_resident(&pid, |p| p.status.clone()) == Some(ProcessStatus::TrapWaiting)
        {
            break;
        }
    }
    assert_eq!(
        sched.test_with_resident(&pid, |p| p.status.clone()),
        Some(ProcessStatus::TrapWaiting),
        "the unresolved cross-module await must re-park before it is woken"
    );

    let reply = Term::tuple(vec![ref_term(&watched), atom(b"done")]);
    assert!(sched.test_with_resident_ops(|residents| residents.deliver_routed(&pid, reply)));
    let (reason, val) = drive_until_exit(&mut sched, &pid, 500)
        .expect("the cross-module await must resume and return");
    assert_eq!(reason, ExitReason::Normal);
    assert_ok_tuple_carrying(&val, &watched);
}

/// A WATCHED message arriving before the deadline resolves the await, and the
/// stale `AwaitTimeout` that fires later must NOT corrupt anything (stale-ref
/// guard): the process has already exited with `{ok, Msg}`.
#[test]
fn message_before_deadline_wins_stale_timeout_is_inert() {
    let (mut sched, pid, reply_ref, _) = spawn_awaiting(5, None, Term::from(50i64));
    let msg = Term::tuple(vec![ref_term(&reply_ref), atom(b"early")]);
    assert!(sched.test_with_resident_ops(|residents| residents.deliver_routed(&pid, msg)));
    let (reason, val) =
        drive_until_exit(&mut sched, &pid, 100).expect("watched send must resolve before deadline");
    assert_eq!(reason, ExitReason::Normal);
    assert_ok_tuple_carrying(&val, &reply_ref);
    // Let the now-stale AwaitTimeout deadline pass and drive: nothing must panic
    // or resurrect the (already-exited) process.
    std::thread::sleep(std::time::Duration::from_millis(60));
    for _ in 0..20 {
        sched.run_one();
    }
    assert!(
        !sched.test_contains_resident(&pid),
        "the process exited cleanly; a stale AwaitTimeout must not resurrect it"
    );
}

// -- (b) link EXIT (the signal-drain / propagation path) ----------------------

#[test]
fn link_exit_terminates_the_awaiting_process() {
    let (mut sched, pid, _, _) = spawn_awaiting(11, None, atom(b"infinity"));

    // A linked peer exits abnormally: the EXIT signal reaches the awaiting
    // (non-trapping) process. Link semantics reach the native await -- the
    // awaiting process TERMINATES with the peer's reason instead of wedging
    // parked on the mailbox await forever.
    let peer = sched.test_admit_resident(SpawnOpts::default());
    assert!(
        sched.test_with_resident_ops(|residents| residents.link(&pid, &peer)),
        "link must register"
    );
    sched.terminate_process(&peer, ExitReason::Abnormal(atom(b"boom")));

    // Drive to Drained: the scheduler finalizes the terminating awaiter.
    for _ in 0..100 {
        if matches!(sched.run_one(), RunResult::Drained) {
            break;
        }
    }
    let terminated = sched
        .test_with_resident(&pid, |p| matches!(p.status, ProcessStatus::Exited))
        .unwrap_or(true); // removed from the store => terminated
    assert!(
        terminated,
        "a linked abnormal EXIT must terminate the awaiting process, not wedge it on the await"
    );
}

/// (b), trap_exit variant -- the promptness fix. A `trap_exit` awaiter's linked
/// abnormal EXIT converts to a buffered `{'EXIT', ..}` message that `take_matching`
/// can't ref-match. Without the observable-exit interrupt an `infinity` await
/// would re-park FOREVER with the exit unread; instead it resolves `interrupted`
/// so the native code observes the exit and can shut down (the A5 promptness
/// contract extending A2 to the mailbox-await seam). The pre-drain
/// `has_pending_observable_exit()` probe catches the still-pending signal --
/// `exit_process` enqueues a `Signal::Exit`, it is not synchronously converted.
#[test]
fn trap_exit_link_exit_interrupts_the_await() {
    let (mut sched, pid, _, _) = spawn_awaiting(13, None, atom(b"infinity"));

    // The awaiter traps exits (a native supervisor-shaped process).
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.flags.trap_exit = true;
        })
        .expect("awaiter resident");

    let peer = sched.test_admit_resident(SpawnOpts::default());
    assert!(
        sched.test_with_resident_ops(|residents| residents.link(&pid, &peer)),
        "link must register"
    );
    sched.terminate_process(&peer, ExitReason::Abnormal(atom(b"boom")));

    let (reason, val) = drive_until_exit(&mut sched, &pid, 200)
        .expect("a trap_exit awaiter's link EXIT must resolve the await, not wedge it");
    assert_eq!(reason, ExitReason::Normal);
    assert!(
        matches!(val.view(), ReprView::Atom(a) if a.atom().as_str() == "interrupted"),
        "a trap_exit survivor's link EXIT must interrupt the await with `interrupted`, got {val:?}"
    );
}
