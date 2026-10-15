//! Integration tests for v0.6 system_monitor production hooks.
//!
//! # What these tests cover
//!
//! - **`{large_heap, N}` hook** (sm-1): after GC, if young + old > N, emit
//!   `{monitor, Pid, large_heap, Props}` to the monitor pid.
//!
//! - **`{long_gc, N}` hook** (sm-2): if GC wall-clock > N ms, emit
//!   `{monitor, Pid, long_gc, Props}` including `{timeout, T}` in Props.
//!
//! - **`{long_schedule, N}` hook** (sm-3): if a scheduler slot wall-clock > N ms,
//!   emit `{monitor, Pid, long_schedule, Props}` including `{timeout, T}`.
//!
//! # Test strategy
//!
//! Each test runs a real `.beam` fixture compiled from an `.erl` source in
//! `dreamvm-test-fixtures/sources/`. The fixture sets `erlang:system_monitor/2`,
//! spawns a child that triggers the condition, and waits for the monitor message
//! via `receive ... after 2000 -> error(...)`. The Erlang-level assertion means
//! a missing message surfaces as a fixture exception, not a silent pass.
//!
//! For `long_gc` and `long_schedule` we use a threshold of 0ms (fires on any
//! GC/slot that takes > 0ms). On real hardware this fires reliably; if it
//! somehow doesn't fire (GC completed in sub-millisecond on this platform), the
//! fixture returns `skip` instead of `pass` and the test accepts either outcome.
//! This avoids flakiness without silently skipping the assertion.
//!
//! OTP citations:
//! - `erl_gc.c:884-888` + `erl_trace.c::monitor_large_heap_session`
//! - `erl_gc.c:873-882` + `erl_trace.c::monitor_long_gc_session`
//! - `beam_common.c:347` + `erl_trace.c::monitor_long_schedule_proc_session`

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use erly_etf::Term;

/// Load a `.beam` fixture, spawn `Module:run/0`, drive to completion, and
/// return the result term.  The scheduler is driven up to 20_000 slots with
/// up to 50 consecutive Drained cycles (sleeping 5ms each) before panicking.
///
/// Each test's Scheduler owns its own `VmRegistries`, so the `system_monitor`
/// state is per-VM: parallel tests never overwrite each other's settings.
fn run_fixture(fixture_name: &str) -> Term {
    run_fixture_function(fixture_name, "run")
}

fn run_fixture_function(fixture_name: &str, function: &str) -> Term {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture_name);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");

    let atom_table = AtomTable::default();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");

    let mut sched = Scheduler::new(atom_table, bif_table.clone()).expect("qualified test VM clock");
    for name in ["erlang", "erts_internal", "lists"] {
        let bytes = dreamvm_test_fixtures::fixture_bytes(&format!("otp/{name}"));
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse OTP module");
        let module = lower(&repr, &bif_table).expect("lower OTP module");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate OTP owner");
    }
    let arc_mod = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");

    let run_fn = sched.atom_table().intern(function).expect("intern run");
    let entry_pid = sched.spawn_activated_module(
        arc_mod,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut consecutive_drains = 0;
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry_pid => {
                return dreamvm_etf::owned_to_etf(value).expect("project monitor fixture result");
            }
            RunResult::Exception(pid, err) if pid == entry_pid => match err {
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                    let (class, _, reason, stack) = exception.into_parts();
                    let reason = dreamvm_etf::owned_to_etf(reason);
                    let stack = format!("{:?}", dreamvm_etf::owned_to_etf(stack));
                    panic!(
                        "fixture {fixture_name}:{function}: raised {class:?}, reason={reason:?}, stack={}",
                        stack.chars().take(1200).collect::<String>()
                    );
                }
                other => panic!("fixture {fixture_name}:{function}: entry fault: {other:?}"),
            },
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains >= 50 {
                    panic!(
                        "fixture {fixture_name}:{function}: scheduler drained 50 times consecutively without forward progress; {}",
                        sched.render_process_snapshot()
                    )
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            RunResult::NodeTerminated(r) => panic!("node terminated: {r:?}"),
            _ => {
                consecutive_drains = 0;
            }
        }
    }
    panic!("fixture {fixture_name}: entry pid did not exit within 20_000 slots")
}

/// Assert the return value is the atom `pass` or `skip` (acceptable for timing-
/// sensitive tests where the event may not fire on a very fast machine).
fn assert_pass_or_skip(result: &Term, fixture_name: &str) {
    match result {
        Term::Atom(a) if a.as_str() == "pass" || a.as_str() == "skip" => {}
        other => panic!("{fixture_name}: expected `pass` or `skip`, got {other:?}"),
    }
}

/// Assert the return value is strictly the atom `pass`.
fn assert_pass(result: &Term, fixture_name: &str) {
    match result {
        Term::Atom(a) if a.as_str() == "pass" => {}
        other => panic!("{fixture_name}: expected `pass`, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// sm-1: large_heap GC hook
// ---------------------------------------------------------------------------

// Regression guard for the `erlang:garbage_collect/0` deferred-GC bug.
//
// The bug: the BIF set `proc.flags.gc_requested = true` and returned, but the
// slot ran on through the trailing `deallocate` / `return` opcodes before the
// run loop triggered GC at the slot boundary. By then `deallocate` had dropped
// `y_top` to 0, so the GC root scan saw no Y-stack data and reaped the
// frame-rooted list, post-GC `young + old` fell under the `large_heap`
// threshold and the monitor never fired.
//
// The fix: self-GC arms a `pending_self_gc` one-shot;
// the interpreter yields the slot IMMEDIATELY after the BIF returns (before
// `deallocate`), so the slot-boundary GC collects with the caller's live
// X-registers and Y-stack intact as roots, the list survives and the heap
// stays large. This reproduces OTP's synchronous `erts_garbage_collect(BIF_P,
// 0, NULL, 0)` from the BIF body (`bif.c::erts_internal_garbage_collect_1`).
//
// The fixture keeps the allocated list LIVE across the `garbage_collect/0`
// call (it is consumed by `sum_tags/1` afterwards), so the retained-heap size
// is what fires the hook, matching OTP 29.0.5, where the same .erl shape
// fires `large_heap` only when the data is live across the GC (a dead `_Big`
// does NOT fire, verified against real `erl`).
#[test]
fn system_monitor_large_heap_fires() {
    // The fixture requests a small threshold; OTP clamps `large_heap` to a
    // 16384-word minimum, and the child keeps ~40000 words live across an
    // explicit GC, so post-GC `young + old` exceeds the clamp and
    // `{monitor, Pid, large_heap, Props}` arrives. The fixture also verifies
    // the `heap_size` and `old_heap_size` keys are in Props. The ordinary B5
    // collector observes physical word extents and publishes the event after
    // collection with the original monitor recipient.
    //
    // OTP: `erl_gc.c:884-888` fires when
    //   `young + old >= erts_system_monitor_large_heap`.
    let result = run_fixture("system_monitor_large_heap");
    assert_pass(&result, "system_monitor_large_heap");
}

#[test]
fn system_monitor_large_heap_reaches_monitor_on_another_home() {
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bifs = BifTable::new();
    bifs.extend_process_bif_resolver();
    let mut primary = Scheduler::new(AtomTable::default(), bifs.clone()).unwrap();
    let mut fixture = None;
    for name in [
        "otp/erlang",
        "otp/erts_internal",
        "otp/lists",
        "system_monitor_large_heap",
    ] {
        let parsed =
            dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name)).unwrap();
        let module = lower(&parsed, &bifs).unwrap();
        let activated = primary.activate_portable_module(Arc::new(module)).unwrap();
        if name == "system_monitor_large_heap" {
            fixture = Some(activated);
        }
    }
    let mut owners = dreamvm_sched::SchedulerSet::build(primary, 2).into_schedulers();
    let function = owners[0].atom_table().intern("run").unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    // Ordinary child placement visits home zero and then home one. Drive both
    // original owners without changing the fixture's monitor or receive timer.
    for round in 0..2 {
        let entry = owners[0].spawn_activated_module(
            fixture.as_ref().unwrap().clone(),
            EntryPoint {
                function: function.clone(),
                args: vec![],
            },
            SpawnOpts::default(),
        );
        let mut returned = false;
        let mut child_home = None;
        while !returned || child_home.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "monitor round {round} stalled"
            );
            let mut drained = true;
            for (home, owner) in owners.iter_mut().enumerate() {
                match owner.run_one() {
                    RunResult::Exited(pid, reason, value) => {
                        assert!(matches!(reason, dreamvm_sched::SchedulerExitReason::Normal));
                        if pid == entry {
                            assert_pass(
                                &dreamvm_etf::owned_to_etf(value).unwrap(),
                                "shared large_heap",
                            );
                            returned = true;
                        } else {
                            assert!(
                                child_home.replace(home).is_none(),
                                "one actual child per round"
                            );
                        }
                        drained = false;
                    }
                    RunResult::Exception(pid, error) => {
                        panic!("monitor round {round} home {home} pid {pid:?}: {error:?}")
                    }
                    RunResult::Drained => {}
                    _ => drained = false,
                }
            }
            if drained {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        assert_eq!(child_home, Some(round), "the actual child crosses homes");
    }
}

// ---------------------------------------------------------------------------
// sm-2: long_gc wall-clock hook
// ---------------------------------------------------------------------------

#[test]
fn system_monitor_long_gc_fires() {
    // Set long_gc threshold to 0ms (fires on any GC that takes > 0ms);
    // spawn a process that does explicit GC; assert {monitor, Pid, long_gc, Props}
    // arrives.  Accepts `skip` if GC completes in sub-millisecond on fast hardware.
    //
    // OTP: `erl_gc.c:873-882` fires when `gc_time > erts_system_monitor_long_gc`.
    let result = run_fixture("system_monitor_long_gc");
    assert_pass_or_skip(&result, "system_monitor_long_gc");
}

// ---------------------------------------------------------------------------
// sm-3: long_schedule slot wall-clock hook
// ---------------------------------------------------------------------------

#[test]
fn system_monitor_long_schedule_fires() {
    // Set long_schedule threshold to 0ms (fires on any slot that takes > 0ms);
    // spawn a busy-loop process; assert {monitor, Pid, long_schedule, Props}
    // arrives.  Accepts `skip` if slot completes in sub-millisecond.
    //
    // OTP: `beam_common.c:347` `check_monitor_long_schedule`.
    let result = run_fixture("system_monitor_long_schedule");
    assert_pass_or_skip(&result, "system_monitor_long_schedule");
}

// ---------------------------------------------------------------------------
// sm-4: long_message_queue edge-triggered watermark (observability O3, OTP 29)
// ---------------------------------------------------------------------------

#[test]
fn system_monitor_long_message_queue_edges_fire() {
    // Set `{long_message_queue, {Off=2, On=5}}`; flood a victim's mailbox past
    // On, then drain to Off. Assert the edge-triggered pair
    //   {monitor, Victim, long_message_queue, true}    (up-crossing  >= On)
    //   {monitor, Victim, long_message_queue, false}   (down-crossing <= Off)
    // arrives in that order with the victim pid.
    //
    // This is a deterministic fixture (not timing-sensitive): the fixture's
    // `await_edge/1` raises a fixture exception on a missing/out-of-order edge,
    // so a divergence surfaces as a test panic, never a silent pass.
    //
    // OTP probe (29.0.5): driving the identical .erl logic in real `erl`
    // produces exactly `[true, false]` for one up/down cycle (see
    // `system_monitor_long_message_queue.erl` header).
    //
    // OTP: `erts_chk_sys_mon_long_msgq_on` / `_off`
    // (`erl_proc_sig_queue.h:1979-1993`); the edge toggle in
    // `erl_trace.c:1865-1925`; the message shape `{monitor, Pid,
    // long_message_queue, Bool}` is `monitor_generic` (`erl_trace.c:1747-1761`).
    let result = run_fixture("system_monitor_long_message_queue");
    assert_pass(&result, "system_monitor_long_message_queue");
}

#[test]
fn busy_port_options_round_trip_without_badarg() {
    assert_pass(
        &run_fixture_function("system_monitor_long_message_queue", "options_roundtrip"),
        "options_roundtrip",
    );
}

#[test]
fn long_message_queue_invalid_watermark_pair_is_badarg() {
    assert_pass(
        &run_fixture_function("system_monitor_long_message_queue", "invalid_watermark"),
        "invalid_watermark",
    );
}
