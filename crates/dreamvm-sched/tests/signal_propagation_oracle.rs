//! Signal-propagation oracle tests for DREAM's scheduler integration.
//!
//! # Purpose
//!
//! These tests capture OTP-canonical signal-propagation semantics as
//! executable oracles: known input sequences -> known observation sequences.
//! The signal queue is the fairness backbone; getting delivery order wrong
//! causes spawn-restart loops, missed monitor DOWNs, and supervisor
//! table corruption.
//!
//! Each test drives the DREAM scheduler end-to-end (spawn -> signal -> drain
//! via `run_one`) and asserts the exact observation the process makes (mailbox
//! message shape, exit reason, alive/dead status). This is the integration
//! complement to the unit-level `dreamvm-process::table` tests that verify
//! signal enqueuing without running the interpreter.
//!
//! # OTP citations
//!
//! - ADR 0008 (differential testing discipline): every scenario here has a
//!   C BEAM counterpart that produces the same observable outcome.
//!
//! - `erts/emulator/beam/erl_proc_sig_queue.c`:
//!   - `handle_exit_signal` (line ~4633): exit signal routing; trap_exit
//!     gate (line ~4741); kill bypass; `link_exit` distinction.
//!   - `handle_monitor_down` (line ~1720): DOWN -> `{'DOWN', Ref, process,
//!     Pid, Reason}` conversion.
//!   - `erts_proc_notify_new_sig` (line ~2400): wakeup on signal enqueue.
//!   - `erts_proc_sig_receive_helper` (line ~7716): drain at LoopRec.
//!   - `erts_proc_sig_send_demonitor` (line ~2629): demonitor flush path.
//!
//! # Coverage map
//!
//! | Scenario                                                    | Test name                                       |
//! |-------------------------------------------------------------|-------------------------------------------------|
//! | Linked normal exit, partner non-trapping -> nothing         | `linked_normal_exit_is_noop_for_non_trapping`   |
//! | Linked normal exit, partner trapping -> {EXIT,Pid,normal}   | `linked_normal_exit_delivers_message_when_trapping` |
//! | Linked abnormal exit, partner non-trapping -> partner dies  | `linked_abnormal_exit_kills_non_trapping_partner` |
//! | Linked abnormal exit, partner trapping -> {EXIT,Pid,Reason} | `linked_abnormal_exit_delivers_message_when_trapping` |
//! | Monitor target exits -> {DOWN,Ref,process,Pid,Reason}       | `monitor_down_delivered_when_target_exits`      |
//! | Demonitor before target exits -> no DOWN                    | `demonitor_before_exit_suppresses_down`         |
//! | Demonitor + flush scrubs in-flight DOWN                     | `demonitor_flush_scrubs_inflight_down`          |
//! | trap_exit flip mid-link -> late flip traps the exit         | `trap_exit_flip_after_link_before_drain`        |
//! | Link-propagated kill -> trappable (reason stays `kill`)     | `link_propagated_kill_is_trappable`             |
//! | Multiple monitors on same target -> all observers receive DOWN | `multiple_monitors_all_receive_down`          |

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_code_server::ActivatedExecutionModule;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::BifVisibility;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_ir::lower;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_ir::{
    DreamModule, FunctionIr, Instruction, Label, ModuleValue, Operand, PortableModuleAtomImage,
    Register,
};
use dreamvm_process::SpawnOpts;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_process::{ExitReason, ProcessStatus};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_sched::InterpError;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_sched::{CrossSchedSignal, SchedulerExitReason};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::BifResolver;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::OwnedTerm;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::Ref;
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{AtomIndex, Pid};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
#[cfg(feature = "term-heap-kernel-migration")]
use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Build a `DreamModule` that parks on a receive, accepts the first message,
/// and returns `ok`.
///
/// Bytecode:
/// ```
/// Label(1):  LoopRec { fail: L2, dst: X0 }
///            RemoveMessage
///            Move { Atom(ok) -> X0 }
///            Return
/// Label(2):  Wait { start: L1 }
/// ```
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn recv_any_module(
    scheduler: &mut Scheduler,
    mod_suffix: &str,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    let module_atom: erly_symbols::Atom =
        format!("recv_{mod_suffix}").parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "run".parse().expect("function atom");
    let ok_atom: erly_symbols::Atom = "ok".parse().expect("ok atom");
    let atom_image = PortableModuleAtomImage::new(vec![
        module_atom.clone(),
        function_atom.clone(),
        ok_atom.clone(),
    ])
    .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let ok_idx = atom_image.locus_of(&ok_atom).expect("ok locus");
    let func_name = scheduler.atom_table().intern("run").expect("intern");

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

/// Construct a fresh `Scheduler`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn make_sched() -> Scheduler {
    Scheduler::new(AtomTable::default(), BifTable::new())
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_bif_table() -> BifTable {
    fn unexpected_fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> dreamvm_bif_traits::NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut table = BifTable::new();
    table.extend_process_bif_resolver();
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| {
            table
                .resolve_bif(&Atom::known(module), &Atom::known(function), arity)
                .is_none()
        })
        .map(|(module, function, arity)| BifRegistration {
            module,
            function,
            arity,
            cost_model: BifCostModel::Constant(1),
            func: unexpected_fixture_bif,
            cost_metadata: dreamvm_error::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        })
        .collect::<Vec<_>>();
    table.extend_entries(missing);
    table
}

#[cfg(feature = "term-heap-kernel-migration")]
fn selected_link_residents(
    scheduler: &mut Scheduler,
    left: &dreamvm_term::Pid,
    right: &dreamvm_term::Pid,
) {
    for (owner, peer) in [(left, right), (right, left)] {
        scheduler
            .test_with_resident_mut_preserving_membership(owner, |process| {
                process
                    .try_reserve_selected_process_link()
                    .expect("the selected link half reserves storage");
                process.commit_selected_process_link(peer.clone());
            })
            .expect("both selected link peers remain resident");
    }
    assert_eq!(
        scheduler.test_with_resident(left, |process| process.selected_process_link_state(right)),
        Some((true, false)),
    );
    assert_eq!(
        scheduler.test_with_resident(right, |process| process.selected_process_link_state(left)),
        Some((true, false)),
    );
}

/// Spawn a receive-any process and run it until it parks (Waiting).
/// Returns the PID.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn spawn_parked(sched: &mut Scheduler, mod_suffix: &str) -> Pid {
    let (module, func_idx) = recv_any_module(sched, mod_suffix);
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    // Drive until parked.
    loop {
        match sched.run_one() {
            RunResult::Waiting(p) if p == pid => break,
            RunResult::Drained => panic!("drained before parking"),
            _ => {}
        }
    }
    assert_eq!(
        sched
            .test_with_resident(&pid, |process| process.status.clone())
            .unwrap(),
        ProcessStatus::Waiting,
        "process must be Waiting after spawn_parked"
    );
    pid
}

/// Mint a fresh reference in the scheduler's VM identity domain.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn make_ref(sched: &Scheduler) -> Ref {
    sched.process_services().mint_ref()
}

/// Drive the scheduler, returning when `pid` exits. Panics if no exit in
/// `budget` slots -- guards against infinite loops in broken scenarios.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn drive_to_exit(sched: &mut Scheduler, pid: &Pid, budget: usize) -> RunResult {
    for _ in 0..budget {
        let r = sched.run_one();
        match &r {
            RunResult::Exited(p, ..) | RunResult::Exception(p, ..) if p == pid => return r,
            RunResult::Drained => panic!("scheduler drained before {pid:?} exited"),
            _ => {}
        }
    }
    panic!("process {pid:?} did not exit within {budget} slots")
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_process_flag_trap_exit_converts_linked_abnormal_exit() {
    let bifs = selected_bif_table();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_flag_selected",
    ))
    .expect("parse selected process_flag fixture");
    let module = lower(&repr, &bifs).expect("lower selected trap_exit fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs);
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate selected trap_exit fixture");
    let function = scheduler
        .atom_table()
        .intern("trap_exit_consumer")
        .expect("intern selected trap_exit entry");
    let target = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    loop {
        match scheduler.run_one() {
            RunResult::Waiting(pid) if pid == target => break,
            RunResult::Exception(pid, error) if pid == target => {
                panic!("selected trap_exit caller raised before flag commitment: {error:?}")
            }
            RunResult::Exited(pid, reason, value) if pid == target => {
                panic!(
                    "selected trap_exit caller exited before flag commitment: {reason:?} {value:?}"
                )
            }
            RunResult::Drained => panic!("selected trap_exit caller did not commit the flag"),
            _ => {}
        }
    }
    assert_eq!(
        scheduler.test_with_resident(&target, |process| process.flags.trap_exit),
        Some(true),
        "the real process_flag/2 call commits before the linked exit arrives",
    );

    let source = scheduler.test_admit_resident(SpawnOpts::default());
    selected_link_residents(&mut scheduler, &target, &source);
    scheduler
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::Exit {
            target: target.clone(),
            from: source,
            reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("boom")),
            link_exit: true,
            priority: false,
        });

    let mut terminal = None;
    for _ in 0..100 {
        let result = scheduler.run_one();
        if matches!(
            &result,
            RunResult::Exited(pid, ..) | RunResult::Exception(pid, ..) if pid == &target
        ) {
            terminal = Some(result);
            break;
        }
    }
    match terminal.expect("selected trap_exit consumer reaches a terminal") {
        RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == target => {
            assert_eq!(
                value.as_portable_atom().map(|atom| atom.as_str()),
                Some("trapped"),
                "the linked abnormal exit becomes the EXIT tuple consumed by BEAM",
            );
        }
        other => panic!("selected trap_exit consumer did not exit normally: {other:?}"),
    }
}

/// OTP `handle_exit_signal` removes the link even when a nontrapping receiver
/// ignores `normal`. A later linked `kill` remains `kill` at that receiver's
/// terminal; only a direct `exit/2` kill is rewritten to `killed`.
#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_nontrapping_linked_exit_cleans_link_and_preserves_kill() {
    let bifs = selected_bif_table();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_flag_selected",
    ))
    .expect("parse selected process_flag fixture");
    let module = lower(&repr, &bifs).expect("lower selected trap_exit fixture");
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs);
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate selected trap_exit fixture");
    let watcher_module = std::sync::Arc::clone(&module);
    let function = scheduler
        .atom_table()
        .intern("trap_exit_consumer")
        .expect("intern selected trap_exit entry");
    let target = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..100 {
        match scheduler.run_one() {
            RunResult::Waiting(pid) if pid == target => break,
            RunResult::Exited(pid, reason, value) if pid == target => {
                panic!("the receive fixture exited before its wait: {reason:?} {value:?}")
            }
            RunResult::Exception(pid, error) if pid == target => {
                panic!("the receive fixture raised before its wait: {error:?}")
            }
            _ => {}
        }
    }
    assert_eq!(
        scheduler.test_with_resident(&target, |process| process.flags.trap_exit),
        Some(true),
        "the real BEAM caller reaches the receive after process_flag/2",
    );
    scheduler
        .test_with_resident_mut_preserving_membership(&target, |process| {
            process.flags.trap_exit = false;
        })
        .expect("the parked fixture remains resident");
    let source = scheduler.test_admit_resident(SpawnOpts::default());
    selected_link_residents(&mut scheduler, &target, &source);

    scheduler
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::Exit {
            target: target.clone(),
            from: source.clone(),
            reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("normal")),
            link_exit: true,
            priority: false,
        });
    for _ in 0..100 {
        let _ = scheduler.run_one();
        if scheduler.test_with_resident(&target, |process| {
            process.selected_process_link_state(&source)
        }) == Some((false, false))
        {
            break;
        }
    }
    assert_eq!(
        scheduler.test_with_resident(&target, |process| {
            process.selected_process_link_state(&source)
        }),
        Some((false, false)),
        "the ignored normal exit removes the selected link",
    );
    let watcher_function = scheduler
        .atom_table()
        .intern("trap_exit_reason_consumer")
        .expect("intern selected reason observer");
    let watcher = scheduler.spawn_activated_module(
        watcher_module,
        EntryPoint {
            function: watcher_function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..100 {
        match scheduler.run_one() {
            RunResult::Waiting(pid) if pid == watcher => break,
            RunResult::Exited(pid, reason, value) if pid == watcher => {
                panic!("the reason observer exited before its wait: {reason:?} {value:?}")
            }
            RunResult::Exception(pid, error) if pid == watcher => {
                panic!("the reason observer raised before its wait: {error:?}")
            }
            _ => {}
        }
    }
    assert_eq!(
        scheduler.test_with_resident(&watcher, |process| process.flags.trap_exit),
        Some(true),
    );
    selected_link_residents(&mut scheduler, &target, &watcher);
    selected_link_residents(&mut scheduler, &target, &source);
    scheduler
        .cross_sched_inbox_sender()
        .send(CrossSchedSignal::Exit {
            target: target.clone(),
            from: source,
            reason: OwnedTerm::portable_atom(erly_symbols::Atom::known("kill")),
            link_exit: true,
            priority: false,
        });
    let terminal = (0..100)
        .map(|_| scheduler.run_one())
        .find(|result| {
            matches!(
                result,
                RunResult::Exited(pid, ..) | RunResult::Exception(pid, ..) if pid == &watcher
            )
        })
        .expect("the real BEAM watcher receives the linked exit");
    match terminal {
        RunResult::Exited(pid, SchedulerExitReason::Normal, reason) if pid == watcher => {
            assert_eq!(
                reason.as_portable_atom().map(|atom| atom.as_str()),
                Some("kill"),
                "a linked kill stays kill through the nontrapping victim's terminal",
            );
        }
        other => panic!("the linked exit observer did not return kill: {other:?}"),
    }
    assert!(
        !scheduler.test_contains_resident(&target),
        "the nontrapping victim dies before its watcher receives the EXIT message",
    );
}

#[cfg(feature = "term-heap-kernel-migration")]
#[test]
fn selected_direct_kill_owner_exit_publishes_linked_killed() {
    let bifs = selected_bif_table();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_flag_selected",
    ))
    .expect("parse selected process_flag fixture");
    let module = lower(&repr, &bifs).expect("lower selected reason observer");
    let mut scheduler = Scheduler::new(AtomTable::default(), bifs);
    let module = scheduler
        .activate_portable_module(std::sync::Arc::new(module))
        .expect("activate selected reason observer");
    let function = scheduler
        .atom_table()
        .intern("trap_exit_reason_consumer")
        .expect("intern selected reason observer");
    let target = scheduler.spawn_activated_module(
        module,
        EntryPoint {
            function,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    for _ in 0..100 {
        match scheduler.run_one() {
            RunResult::Waiting(pid) if pid == target => break,
            RunResult::Exited(pid, reason, value) if pid == target => {
                panic!("the reason observer exited before its wait: {reason:?} {value:?}")
            }
            RunResult::Exception(pid, error) if pid == target => {
                panic!("the reason observer raised before its wait: {error:?}")
            }
            _ => {}
        }
    }
    assert_eq!(
        scheduler.test_with_resident(&target, |process| process.flags.trap_exit),
        Some(true),
    );
    let source = scheduler.test_admit_resident(SpawnOpts::default());
    selected_link_residents(&mut scheduler, &target, &source);

    scheduler.terminate_process(&source, dreamvm_process::ExitReason::Kill);
    let terminal = (0..100)
        .map(|_| scheduler.run_one())
        .find(|result| {
            matches!(
                result,
                RunResult::Exited(pid, ..) | RunResult::Exception(pid, ..) if pid == &target
            )
        })
        .expect("the real BEAM watcher receives the direct-kill owner exit");
    match terminal {
        RunResult::Exited(pid, SchedulerExitReason::Normal, reason) if pid == target => {
            assert_eq!(
                reason.as_portable_atom().map(|atom| atom.as_str()),
                Some("killed"),
                "direct kill is rewritten once before link propagation",
            );
        }
        other => panic!("the direct-kill observer did not return killed: {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Scenario 1: Linked process exits NORMALLY, partner is NON-TRAPPING.
//
// OTP: a normal exit from a linked process does NOT kill the partner and does
// NOT deliver any message. `handle_exit_signal` (erl_proc_sig_queue.c:4741)
// silently consumes normal exits for non-trapping processes.
//
// Expected:
//   - Partner receives Signal::Exit { link_exit: true, reason: Normal }.
//   - Drain: non-trap + Normal -> silently consumed.
//   - Partner stays alive and never receives any EXIT message.
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn linked_normal_exit_is_noop_for_non_trapping() {
    // Two processes: A (receives any msg), B (also parked).
    // They are linked. B exits normally. A must stay alive with no message.
    let mut sched = make_sched();

    let pid_a = spawn_parked(&mut sched, "a1");
    let pid_b = spawn_parked(&mut sched, "b1");

    // Establish the bidirectional link.
    assert!(
        sched.test_with_resident_ops(|residents| residents.link(&pid_a, &pid_b)),
        "link must succeed for two live processes"
    );

    // B exits normally (simulates a natural normal return after link).
    sched.terminate_process(&pid_b, ExitReason::Normal);

    // Drain any pending wakeups and process A through a full slot.
    // A is woken by exit_process (it's in B's link set and was Waiting),
    // hits LoopRec, drains the Signal::Exit{Normal, link_exit:true},
    // which is a no-op -- then re-parks (mailbox still empty).
    let mut observed_exit = false;
    for _ in 0..10 {
        match sched.run_one() {
            RunResult::Exception(p, ..) | RunResult::Exited(p, ExitReason::Abnormal(_), ..)
                if p == pid_a =>
            {
                observed_exit = true;
                break;
            }
            RunResult::Waiting(p) if p == pid_a => break, // re-parked: correct
            RunResult::Drained => break,
            _ => {}
        }
    }

    assert!(
        !observed_exit,
        "non-trapping partner must NOT die on a linked normal exit (OTP erl_proc_sig_queue.c:4758)"
    );
    assert!(
        sched.test_contains_resident(&pid_a),
        "partner A must remain alive after a linked normal exit"
    );
    assert_eq!(
        sched
            .test_with_resident(&pid_a, |process| process.inbox.message_len())
            .unwrap(),
        0,
        "partner A's mailbox must be empty: normal exit to non-trapping is a no-op"
    );
}

// ---------------------------------------------------------------------------
// Scenario 2: Linked process exits NORMALLY, partner IS TRAPPING.
//
// OTP: when the partner traps exits, a normal linked exit delivers
// `{'EXIT', From, normal}` to the trapping partner's mailbox.
// `erl_proc_sig_queue.c:1762` -- normal exit is still delivered as a message
// if the receiver has F_TRAP_EXIT set.
//
// Expected:
//   - Partner A has trap_exit = true.
//   - B exits normally.
//   - A's signal queue receives Signal::Exit { link_exit: true, Normal }.
//   - Drain: trap_exit=true + Normal -> {'EXIT', From, normal} in mailbox.
//   - A then matches and exits normally itself (recv any).
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn linked_normal_exit_delivers_message_when_trapping() {
    let mut sched = make_sched();

    let pid_a = spawn_parked(&mut sched, "a2");
    let pid_b = spawn_parked(&mut sched, "b2");

    // Enable trap_exit on A BEFORE the link/exit (but the test also works
    // after since trap_exit is read at drain time, not send time).
    sched
        .test_with_resident_mut_preserving_membership(&pid_a, |process| {
            process.flags.trap_exit = true;
        })
        .unwrap();

    sched.test_with_resident_ops(|residents| residents.link(&pid_a, &pid_b));

    // B exits normally.
    sched.terminate_process(&pid_b, ExitReason::Normal);

    // A is woken, drains the EXIT signal (converted to {'EXIT', B, normal}
    // since A traps), then finds the message at LoopRec -> exits normally.
    let result = drive_to_exit(&mut sched, &pid_a, 20);
    assert!(
        matches!(result, RunResult::Exited(ref p, ExitReason::Normal, ..) if p == &pid_a),
        "trapping partner A must exit normally after receiving {{'EXIT', B, normal}}; got: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Scenario 3: Linked process exits ABNORMALLY, partner is NON-TRAPPING.
//
// OTP: a non-trapping process dies when it receives a linked abnormal exit.
// `handle_exit_signal` line ~4741: if !trap_exit and reason is not normal,
// process is killed with that reason.
//
// Expected:
//   - A has trap_exit = false.
//   - B exits with reason `boom`.
//   - A's signal queue receives Signal::Exit { link_exit: true, Abnormal(boom) }.
//   - A dies with reason `boom` (RunResult::Exception).
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn linked_abnormal_exit_kills_non_trapping_partner() {
    let mut sched = make_sched();

    let pid_a = spawn_parked(&mut sched, "a3");
    let pid_b = spawn_parked(&mut sched, "b3");

    sched.test_with_resident_ops(|residents| residents.link(&pid_a, &pid_b));

    let boom_idx = sched.atom_table().intern("boom").expect("intern");
    sched.terminate_process(
        &pid_b,
        ExitReason::Abnormal(Term::atom_indexed(boom_idx.clone())),
    );

    // A is woken, drains the linked exit, dies (non-trapping + abnormal).
    let result = drive_to_exit(&mut sched, &pid_a, 20);
    match result {
        RunResult::Exception(ref p, InterpError::Exception(ref exc)) if p == &pid_a => {
            assert_eq!(
                exc.value,
                Term::atom_indexed(boom_idx),
                "exit reason must be `boom`, the linked partner's reason; got {:?}",
                exc.value
            );
        }
        other => panic!(
            "non-trapping A must die with reason `boom` on linked abnormal exit; got: {other:?}"
        ),
    }

    assert!(
        !sched.test_contains_resident(&pid_a),
        "dead process must be removed from resident storage"
    );
}

// ---------------------------------------------------------------------------
// Scenario 4: Linked process exits ABNORMALLY, partner IS TRAPPING.
//
// OTP: a trapping process receives `{'EXIT', From, Reason}` as a mailbox
// message and stays alive. `erl_proc_sig_queue.c:1762`.
//
// Expected:
//   - A has trap_exit = true.
//   - B exits with reason `crash`.
//   - A receives {'EXIT', B, crash} in mailbox; matches it; exits normally.
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn linked_abnormal_exit_delivers_message_when_trapping() {
    let mut sched = make_sched();

    let pid_a = spawn_parked(&mut sched, "a4");
    let pid_b = spawn_parked(&mut sched, "b4");

    sched
        .test_with_resident_mut_preserving_membership(&pid_a, |process| {
            process.flags.trap_exit = true;
        })
        .unwrap();

    sched.test_with_resident_ops(|residents| residents.link(&pid_a, &pid_b));

    let crash_idx = sched.atom_table().intern("crash").expect("intern");
    sched.terminate_process(&pid_b, ExitReason::Abnormal(Term::atom_indexed(crash_idx)));

    // A is woken, drains EXIT -> {'EXIT', B, crash} in mailbox, then LoopRec
    // finds the message, RemoveMessage consumes it, process exits normally.
    let result = drive_to_exit(&mut sched, &pid_a, 20);
    assert!(
        matches!(result, RunResult::Exited(ref p, ExitReason::Normal, ..) if p == &pid_a),
        "trapping A must exit normally after receiving {{'EXIT', B, crash}}; got: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Scenario 5: Monitor target exits -> observer receives {'DOWN', Ref, process, Pid, Reason}.
//
// OTP: when a monitored process exits, every observer's signal queue
// receives Signal::Down. The drain at LoopRec converts it to the canonical
// `{'DOWN', MonitorRef, process, Pid, Reason}` mailbox message.
// `erl_proc_sig_queue.c:handle_monitor_down` line ~1720.
//
// Expected:
//   - A monitors B with ref R.
//   - B exits with reason `oops`.
//   - A's signal queue receives Signal::Down { ref_id: R, object: Pid(B), reason: oops }.
//   - A is woken, drains -> {'DOWN', R, process, B, oops} in mailbox.
//   - A then matches the DOWN message and exits normally.
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn monitor_down_delivered_when_target_exits() {
    let mut sched = make_sched();

    let pid_a = spawn_parked(&mut sched, "obs5");
    let pid_b = spawn_parked(&mut sched, "tgt5");

    let mref = make_ref(&sched);
    sched
        .test_with_resident_ops(|residents| residents.monitor(&pid_a, &pid_b, mref))
        .expect("monitor must succeed for two live processes");

    let oops_idx = sched.atom_table().intern("oops").expect("intern");
    sched.terminate_process(
        &pid_b,
        ExitReason::Abnormal(Term::atom_indexed(oops_idx.clone())),
    );

    // A is woken (exit_process wakes Waiting observers), drains Signal::Down
    // -> {'DOWN', R, process, B, oops} in mailbox, then LoopRec delivers it.
    let result = drive_to_exit(&mut sched, &pid_a, 20);
    assert!(
        matches!(result, RunResult::Exited(ref p, ExitReason::Normal, ..) if p == &pid_a),
        "observer A must exit normally after receiving the DOWN message; got: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Scenario 6: Demonitor BEFORE target exits -> no DOWN is delivered.
//
// OTP: `demonitor(Ref)` removes the monitor from both sides. If the target
// subsequently exits, the `still_subscribed` check in `drain_signals` sees
// `monitors_out[ref]` is absent and discards any in-flight Signal::Down.
// `erts_proc_sig_send_demonitor` in `erl_proc_sig_queue.c:2629`.
//
// Expected:
//   - A monitors B with ref R.
//   - A demonitors B (removes the monitor from both sides, no flush needed
//     since target is still alive).
//   - B exits.
//   - A's signal queue has no Signal::Down (cleared by demonitor's symmetric
//     removal from target's monitors_in).
//   - A stays parked, mailbox remains empty.
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn demonitor_before_exit_suppresses_down() {
    let mut sched = make_sched();

    let pid_a = spawn_parked(&mut sched, "obs6");
    let pid_b = spawn_parked(&mut sched, "tgt6");

    let mref_val = make_ref(&sched);
    let mon = sched
        .test_with_resident_ops(|residents| residents.monitor(&pid_a, &pid_b, mref_val.clone()))
        .expect("monitor must succeed");

    // Demonitor while target is still alive: clears both sides.
    let ok =
        sched.test_with_resident_ops(|residents| residents.demonitor(&pid_a, &pid_b, &mon, false));
    assert!(ok, "demonitor must return true for a live observer");

    // B exits. exit_process walks monitors_in -- empty now -- so no DOWN
    // is enqueued anywhere.
    sched.terminate_process(&pid_b, ExitReason::Normal);

    // A must not have been woken (no DOWN); if it was, it would re-park.
    // Run a few slots and confirm A stays alive with empty mailbox.
    for _ in 0..10 {
        match sched.run_one() {
            RunResult::Exception(p, ..) | RunResult::Exited(p, ExitReason::Abnormal(_), ..)
                if p == pid_a =>
            {
                panic!("observer A must not die: no DOWN should have been delivered")
            }
            RunResult::Drained => break,
            _ => {}
        }
    }

    // A is still alive.
    assert!(
        sched.test_contains_resident(&pid_a),
        "observer A must remain alive after demonitor + target exit"
    );
    assert_eq!(
        sched
            .test_with_resident(&pid_a, |process| process.inbox.message_len())
            .unwrap(),
        0,
        "observer A's mailbox must be empty: demonitor before exit suppresses DOWN"
    );
}

// ---------------------------------------------------------------------------
// Scenario 7: Demonitor with `flush: true` AFTER target has already exited
// (Signal::Down is in-flight in the signal queue).
//
// OTP: `demonitor(Ref, [flush])` scrubs an already-queued Signal::Down from
// the observer's signal queue so the caller never sees the DOWN. This is the
// `gen_server:call` pattern for timeout safety.
// `SignalQueue::flush_down_signal` + `flush_down_message` in DREAM mirrors
// `erts_proc_sig_send_demonitor` which handles both the mailbox and outer-
// queue paths (`erl_proc_sig_queue.c`).
//
// Expected:
//   - A monitors B with ref R.
//   - B exits (Signal::Down enqueued in A's signal queue; A woken).
//   - Before A drains the DOWN, caller demonitors with flush=true.
//   - Signal queue is scrubbed; A's mailbox remains empty after draining.
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn demonitor_flush_scrubs_inflight_down() {
    let mut sched = make_sched();

    let pid_a = spawn_parked(&mut sched, "obs7");
    let pid_b = spawn_parked(&mut sched, "tgt7");

    let mref_val = make_ref(&sched);
    let mon = sched
        .test_with_resident_ops(|residents| residents.monitor(&pid_a, &pid_b, mref_val.clone()))
        .expect("monitor must succeed");

    // B exits: enqueues Signal::Down in A's signal queue and wakes A.
    let gone_idx = sched.atom_table().intern("gone").expect("intern");
    sched.terminate_process(&pid_b, ExitReason::Abnormal(Term::atom_indexed(gone_idx)));

    // Verify Signal::Down is now buffered in A's signal queue.
    assert!(
        !sched
            .test_with_resident(&pid_a, |process| process.inbox.signal_is_empty())
            .unwrap(),
        "Signal::Down must be buffered in A's signal queue before flush"
    );

    // Demonitor with flush=true: scrubs the buffered Signal::Down.
    // Target is dead, so the dead-target path fires (see table.rs demonitor).
    let ok =
        sched.test_with_resident_ops(|residents| residents.demonitor(&pid_a, &pid_b, &mon, true));
    assert!(ok, "demonitor must return true for a live observer");

    // Signal queue must now be empty.
    assert!(
        sched
            .test_with_resident(&pid_a, |process| process.inbox.signal_is_empty())
            .unwrap(),
        "flush must scrub the Signal::Down from the signal queue"
    );

    // Run A: it was woken, hits LoopRec, no signals to drain, no messages ->
    // re-parks. Its mailbox must remain empty.
    for _ in 0..5 {
        match sched.run_one() {
            RunResult::Waiting(p) if p == pid_a => break,
            RunResult::Drained => break,
            RunResult::Exited(p, ..) | RunResult::Exception(p, ..) if p == pid_a => {
                panic!("flushed observer must not die or exit with a DOWN message")
            }
            _ => {}
        }
    }

    assert_eq!(
        sched
            .test_with_resident(&pid_a, |process| process.inbox.message_len())
            .unwrap(),
        0,
        "observer A's mailbox must be empty after demonitor flush"
    );
}

// ---------------------------------------------------------------------------
// Scenario 8: trap_exit flip MID-LINK -- set trap_exit after linking but
// before the partner dies (and before A drains). The flag must be read at
// drain time, not at signal-send time.
//
// OTP: F_TRAP_EXIT is read inside `handle_exit_signal` when the RECEIVER
// processes the signal from its queue (erl_proc_sig_queue.c:4738), NOT
// when the sender enqueues it. A process can therefore win the race by
// calling `process_flag(trap_exit, true)` between the partner's exit and
// its own next LoopRec.
//
// Expected:
//   - A links to B. A has trap_exit=false at B's exit instant.
//   - B exits with reason `bang`.
//   - exit_process enqueues Signal::Exit { link_exit: true, Abnormal(bang) }
//     into A's signal queue (A still alive).
//   - NOW A sets trap_exit=true (winning the race).
//   - A is woken and drains: reads current trap_exit (true) -> converts to
//     {'EXIT', B, bang} in mailbox -> A receives it -> exits normally.
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn trap_exit_flip_after_link_before_drain() {
    let mut sched = make_sched();

    let pid_a = spawn_parked(&mut sched, "a8");
    let pid_b = spawn_parked(&mut sched, "b8");

    sched.test_with_resident_ops(|residents| residents.link(&pid_a, &pid_b));

    // Confirm A is NOT trapping at B's exit instant.
    assert!(
        !sched
            .test_with_resident(&pid_a, |process| process.flags.trap_exit)
            .unwrap(),
        "A must not be trapping at the exit instant (race setup)"
    );

    let bang_idx = sched.atom_table().intern("bang").expect("intern");
    sched.terminate_process(&pid_b, ExitReason::Abnormal(Term::atom_indexed(bang_idx)));

    // A is alive: exit was queued, not applied synchronously.
    assert!(
        sched.test_contains_resident(&pid_a),
        "A must be alive immediately after exit_process: signal is queued, not applied"
    );

    // A wins the race: flip trap_exit AFTER the signal was enqueued but
    // BEFORE A's next LoopRec drain.
    sched
        .test_with_resident_mut_preserving_membership(&pid_a, |process| {
            process.flags.trap_exit = true;
        })
        .unwrap();

    // A is now woken (it's Runnable). Drive it: drain reads trap_exit=true
    // -> {'EXIT', B, bang} in mailbox -> LoopRec delivers it -> A exits normally.
    let result = drive_to_exit(&mut sched, &pid_a, 20);
    assert!(
        matches!(result, RunResult::Exited(ref p, ExitReason::Normal, ..) if p == &pid_a),
        "A must exit normally after winning the trap_exit race; got: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Scenario 9: Link-propagated `kill` -> TRAPPABLE (reason stays `kill`).
//
// OTP: a direct `exit(Pid, kill)` (link_exit=false) bypasses trap_exit and
// the reason becomes `killed` at the exception site. But a `kill` reason
// that arrives via LINK PROPAGATION (link_exit=true) is handled as a normal
// abnormal exit -- it IS trappable and the reason stays `kill`, not `killed`.
// `erl_proc_sig_queue.c:4738` -- the kill bypass is gated on `link_exit=false`.
//
// Expected:
//   - A traps exits. A and B are linked.
//   - B is killed via exit_process with reason ExitReason::Kill.
//   - B's death propagates to A as Signal::Exit { link_exit: true, Kill }.
//   - A's drain reads trap_exit=true and link_exit=true -> trappable.
//   - {'EXIT', B, kill} is placed in A's mailbox (reason = atom `kill`,
//     not `killed`).
//   - A matches it and exits normally.
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn link_propagated_kill_is_trappable() {
    let mut sched = make_sched();

    let pid_a = spawn_parked(&mut sched, "a9");
    let pid_b = spawn_parked(&mut sched, "b9");

    sched
        .test_with_resident_mut_preserving_membership(&pid_a, |process| {
            process.flags.trap_exit = true;
        })
        .unwrap();

    sched.test_with_resident_ops(|residents| residents.link(&pid_a, &pid_b));

    // Exit B with Kill reason. exit_process propagates Signal::Exit {
    // link_exit: true, reason: Kill } to A (not the direct kill path).
    sched.terminate_process(&pid_b, ExitReason::Kill);

    // A is woken, drains the link-propagated Kill: since link_exit=true,
    // the kill bypass does NOT fire. With trap_exit=true it becomes a message.
    // The message reason must be the atom `kill`, not `killed`.
    let result = drive_to_exit(&mut sched, &pid_a, 20);
    assert!(
        matches!(result, RunResult::Exited(ref p, ExitReason::Normal, ..) if p == &pid_a),
        "trapping A must survive a link-propagated kill (it is trappable); got: {result:?}"
    );
}

// ---------------------------------------------------------------------------
// Scenario 10: Multiple monitors on same target -> ALL observers receive DOWN.
//
// OTP: `exit_process` walks the exiting process's full `monitors_in` map and
// fires one Signal::Down per entry. Two distinct monitors from two distinct
// observers both fire.
//
// Expected:
//   - A monitors B with ref R_a.
//   - C monitors B with ref R_c.
//   - B exits with reason `done`.
//   - Both A and C receive {'DOWN', _, process, B, done} in their mailboxes.
//   - Both A and C match the DOWN and exit normally.
// ---------------------------------------------------------------------------

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn multiple_monitors_all_receive_down() {
    let mut sched = make_sched();

    let pid_a = spawn_parked(&mut sched, "obs10a");
    let pid_c = spawn_parked(&mut sched, "obs10c");
    let pid_b = spawn_parked(&mut sched, "tgt10");

    let mref_a = make_ref(&sched);
    let mref_c = make_ref(&sched);

    sched
        .test_with_resident_ops(|residents| residents.monitor(&pid_a, &pid_b, mref_a))
        .expect("monitor A->B must succeed");
    sched
        .test_with_resident_ops(|residents| residents.monitor(&pid_c, &pid_b, mref_c))
        .expect("monitor C->B must succeed");

    let done_idx = sched.atom_table().intern("done").expect("intern");
    sched.terminate_process(&pid_b, ExitReason::Abnormal(Term::atom_indexed(done_idx)));

    // Both A and C are woken. Drive until both exit (each matches their DOWN).
    let mut a_exited = false;
    let mut c_exited = false;
    for _ in 0..40 {
        match sched.run_one() {
            RunResult::Exited(p, ExitReason::Normal, ..) if p == pid_a => a_exited = true,
            RunResult::Exited(p, ExitReason::Normal, ..) if p == pid_c => c_exited = true,
            RunResult::Exception(p, ..) if p == pid_a || p == pid_c => {
                panic!("observer must exit normally after DOWN, not raise an exception")
            }
            _ => {}
        }
        if a_exited && c_exited {
            break;
        }
    }

    assert!(
        a_exited,
        "observer A must have received and matched the DOWN from B"
    );
    assert!(
        c_exited,
        "observer C must have received and matched the DOWN from B"
    );
}

// ---------------------------------------------------------------------------
// Scenario 11: a process with a pending lethal self-exit signal that RETURNS
// NORMALLY (never reaches a receive) must still die with the lethal reason.
//
// OTP applies a self-targeted `exit/2` signal synchronously: a process body
// like `fun() -> exit(self(), kill) end` dies `killed`, NOT `normal`, even
// though the fun returns. DREAM previously only drained the signal queue at
// receive/yield boundaries, so a self-exit at the tail of a process body was
// silently lost and the process exited `normal` -- a real BEAM-compat bug for
// any code relying on `exit(self(), Reason)` taking effect. The fix drains the
// signal queue at the normal-termination boundary (`return_terminal`).
//
// This oracle pre-queues the self-kill signal the `exit(self(), kill)` BIF
// would push (`reason: Kill, link_exit: false, normal_kills: true`), then runs
// a process whose entry function returns immediately. The expected observation
// is an ABNORMAL exit with reason `killed`, not a normal exit.
//
// OTP: `erts_proc_sig_send_exit` for an `op == EXIT` signal to self forces the
// process exiting; the `kill -> killed` rewrite (`erl_proc_sig_queue.c:4767`)
// applies because `op == ERTS_SIG_Q_OP_EXIT` and `link_exit == false`.
// ---------------------------------------------------------------------------

/// Build a `DreamModule` whose `run/0` returns the atom `ok` immediately --
/// no receive, no yield. Models a process body that finishes promptly.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn return_ok_module(
    scheduler: &mut Scheduler,
) -> (std::sync::Arc<ActivatedExecutionModule>, AtomIndex) {
    let canonical = ["return_ok", "run", "ok"]
        .map(|name| name.parse::<erly_symbols::Atom>().expect("canonical atom"));
    let atom_image = PortableModuleAtomImage::new(canonical.to_vec()).expect("portable atom image");
    let [module_atom, function_atom, ok_atom] = &canonical;
    let mod_name = atom_image.locus_of(module_atom).expect("module locus");
    let function_locus = atom_image.locus_of(function_atom).expect("function locus");
    let ok_idx = atom_image.locus_of(ok_atom).expect("ok locus");
    let func_name = scheduler.atom_table().intern("run").expect("intern");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::Move {
            src: Operand::Literal(Box::new(ModuleValue::Atom(ok_idx))),
            dst: Register::X(0),
        },
        Instruction::Return,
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
        .expect("activate exact return owner");
    (module, func_name)
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
#[test]
fn self_exit_kill_at_tail_dies_killed_not_normal() {
    use dreamvm_process::Signal;
    let mut sched = make_sched();
    let (module, func_idx) = return_ok_module(&mut sched);
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: func_idx,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Pre-queue the self-kill signal the `exit(self(), kill)` BIF emits: a
    // direct (non-link) Exit with reason Kill and the self-exit normal_kills
    // flag set. The process will run `run/0`, hit Return with an empty call
    // stack, and `return_terminal` must drain this signal -> die `killed`.
    sched
        .test_with_resident_mut_preserving_membership(&pid, |process| {
            process.push_signal(Signal::Exit {
                from: pid.clone(),
                reason: ExitReason::Kill,
                link_exit: false,
                normal_kills: true,
                trace_token: None,
                priority: false,
            });
        })
        .expect("spawned process exists");

    let result = drive_to_exit(&mut sched, &pid, 20);
    match result {
        RunResult::Exited(p, ExitReason::Abnormal(reason), _) if p == pid => {
            assert!(
                matches!(reason.view(), ReprView::Atom(a) if a.atom().as_str() == "killed"),
                "self-exit(kill) at the tail must die with reason `killed`, got {reason:?}"
            );
        }
        RunResult::Exception(p, InterpError::Exception(exc)) if p == pid => {
            assert!(
                matches!(exc.value.view(), ReprView::Atom(a) if a.atom().as_str() == "killed"),
                "self-exit(kill) at the tail must die `killed`, got {:?}",
                exc.value
            );
        }
        RunResult::Exited(p, ExitReason::Normal, _) if p == pid => {
            panic!(
                "REGRESSION: process exited `normal` -- the pending self-kill \
                 signal was dropped instead of drained at the return boundary"
            );
        }
        other => panic!("unexpected run result: {other:?}"),
    }
}
