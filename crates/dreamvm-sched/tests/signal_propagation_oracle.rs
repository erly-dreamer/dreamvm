#![cfg(feature = "beam")]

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

use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};

use dreamvm_bif_traits::BifVisibility;

use dreamvm_ir::lower;

use dreamvm_process::SpawnOpts;

use dreamvm_sched::{CrossSchedSignal, SchedulerExitReason};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};

use dreamvm_term::BifResolver;

use dreamvm_term::OwnedTerm;

use erly_symbols::Atom;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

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
            cost_metadata: dreamvm_bif_traits::BifCostMetadata::legacy(),
            capability: None,
            visibility: BifVisibility::Public,
            native_impl: env!("CARGO_PKG_NAME"),
            origin: module_path!(),
        })
        .collect::<Vec<_>>();
    table.extend_entries(missing);
    table
}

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

#[test]
fn selected_process_flag_trap_exit_converts_linked_abnormal_exit() {
    let bifs = selected_bif_table();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_flag_selected",
    ))
    .expect("parse selected process_flag fixture");
    let module = lower(&repr, &bifs).expect("lower selected trap_exit fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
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

#[test]
fn selected_nontrapping_linked_exit_cleans_link_and_preserves_kill() {
    let bifs = selected_bif_table();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_flag_selected",
    ))
    .expect("parse selected process_flag fixture");
    let module = lower(&repr, &bifs).expect("lower selected trap_exit fixture");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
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

#[test]
fn selected_direct_kill_owner_exit_publishes_linked_killed() {
    let bifs = selected_bif_table();
    let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(
        "process_flag_selected",
    ))
    .expect("parse selected process_flag fixture");
    let module = lower(&repr, &bifs).expect("lower selected reason observer");
    let mut scheduler =
        Scheduler::new(AtomTable::default(), bifs).expect("qualified test VM clock");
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
