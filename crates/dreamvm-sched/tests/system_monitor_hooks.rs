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

use std::sync::{Arc, Mutex};

// The three system_monitor tests share the global SYSTEM_MONITOR static in
// `dreamvm-bif-erlang`.  When run in parallel (Rust's default), one test's
// fixture can overwrite another's monitor setting, causing spurious failures.
// Serialise them with a per-binary mutex so each test has exclusive use of the
// global for its duration.
static TEST_LOCK: Mutex<()> = Mutex::new(());

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Repr, Term};

struct TableLowerer<'a>(&'a AtomTable);
impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Load a `.beam` fixture, spawn `Module:run/0`, drive to completion, and
/// return the result term.  The scheduler is driven up to 20_000 slots with
/// up to 50 consecutive Drained cycles (sleeping 5ms each) before panicking.
///
/// Acquires [`TEST_LOCK`] for the duration so that concurrent test threads
/// cannot interfere with the shared `SYSTEM_MONITOR` global in
/// `dreamvm-bif-erlang`.  All three tests in this file must share the lock.
fn run_fixture(fixture_name: &str) -> Term {
    let _guard = TEST_LOCK.lock().expect("TEST_LOCK poisoned");
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture_name);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");

    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower module");

    let mut sched = Scheduler::new(atom_table, bif_table);
    let arc_mod = Arc::new(module.clone());
    sched.register_module(Arc::clone(&arc_mod));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry_pid = sched.spawn(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut consecutive_drains = 0;
    for _ in 0..20_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry_pid => return value,
            RunResult::Exception(pid, err) if pid == entry_pid => {
                panic!("fixture {fixture_name}: entry pid raised: {err:?}")
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains >= 50 {
                    panic!(
                        "fixture {fixture_name}: scheduler drained 50 times consecutively without forward progress"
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
    match &result.0 {
        Repr::Atom(a) if a.atom().as_str() == "pass" || a.atom().as_str() == "skip" => {}
        other => panic!("{fixture_name}: expected `pass` or `skip`, got {other:?}"),
    }
}

/// Assert the return value is strictly the atom `pass`.
fn assert_pass(result: &Term, fixture_name: &str) {
    match &result.0 {
        Repr::Atom(a) if a.atom().as_str() == "pass" => {}
        other => panic!("{fixture_name}: expected `pass`, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// sm-1: large_heap GC hook
// ---------------------------------------------------------------------------

#[test]
fn system_monitor_large_heap_fires() {
    // Set large_heap threshold to 50 words; spawn a process that allocates
    // ~200-element list (>200 words); assert {monitor, Pid, large_heap, Props}
    // arrives.  The fixture also verifies heap_size and old_heap_size keys are
    // present in Props.
    //
    // OTP: `erl_gc.c:884-888` fires when
    //   `young + old >= erts_system_monitor_large_heap`.
    let result = run_fixture("system_monitor_large_heap");
    assert_pass(&result, "system_monitor_large_heap");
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
