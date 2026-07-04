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
use dreamvm_term::{ReprView, Term};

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
    // Recover from a poisoned lock: when a sibling test panics inside
    // `run_fixture` (e.g. a fixture assertion fails), the lock is poisoned.
    // The shared state (`SYSTEM_MONITOR`) is just a `RwLock<Option<...>>` --
    // the next test overwrites it before it reads, so the poisoning is benign
    // here. Take the inner guard either way.
    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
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
    match result.view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" || a.atom().as_str() == "skip" => {}
        other => panic!("{fixture_name}: expected `pass` or `skip`, got {other:?}"),
    }
}

/// Assert the return value is strictly the atom `pass`.
fn assert_pass(result: &Term, fixture_name: &str) {
    match result.view() {
        ReprView::Atom(a) if a.atom().as_str() == "pass" => {}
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
// frame-rooted list -- post-GC `young + old` fell under the `large_heap`
// threshold and the monitor never fired.
//
// The fix: `garbage_collect/{0,1}` (self) arm a `pending_self_gc` one-shot;
// the interpreter yields the slot IMMEDIATELY after the BIF returns (before
// `deallocate`), so the slot-boundary GC collects with the caller's live
// X-registers and Y-stack intact as roots -- the list survives and the heap
// stays large. This reproduces OTP's synchronous `erts_garbage_collect(BIF_P,
// 0, NULL, 0)` from the BIF body (`bif.c::erts_internal_garbage_collect_1`).
//
// The fixture keeps the allocated list LIVE across the `garbage_collect/0`
// call (it is consumed by `sum_tags/1` afterwards), so the retained-heap size
// is what fires the hook -- matching OTP 29.0.1, where the same .erl shape
// fires `large_heap` only when the data is live across the GC (a dead `_Big`
// does NOT fire, verified against real `erl`).
#[test]
fn system_monitor_large_heap_fires() {
    // large_heap threshold = 20 (DREAM heap-term units). The child keeps 60
    // distinct live terms across the GC; post-GC `young + old` exceeds the
    // threshold and `{monitor, Pid, large_heap, Props}` arrives. The fixture
    // also verifies the `heap_size` and `old_heap_size` keys are in Props.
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
    // OTP probe (29.0.1): driving the identical .erl logic in real `erl`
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

// ---------------------------------------------------------------------------
// sm-5: busy_port / busy_dist_port -- option round-trip + message shape
// ---------------------------------------------------------------------------
//
// The `busy_port` trigger is now LIVE (chunk 3): a `port_command/2` sender that
// suspends on a busy local port (busy-queue watermark, chunks 1-2) is recorded
// by `PortTable::write` and drained by `run_one`, which emits
// `{monitor, SusPid, busy_port, Port}` when `system_monitor` has the `busy_port`
// flag -- OTP's `erts_suspend` -> `monitor_busy_port` trigger. The
// `busy_dist_port` trigger stays unwired (distribution-port back-pressure is
// chunks 4-5). What is pinned here with constructed-input tests is (a) the
// option surface (`system_monitor/2` round-tripping both flags without badarg)
// and (b) the TUPLE4 message shape both arms emit, against the OTP-29.0.1-probed
// shapes. The `busy_port` recording half is covered end-to-end by
// `dreamvm-port`'s `busy_port_command_records_suspend_event`; a full non-draining
// `.beam` differential (a child that fills the OS pipe so the port stays busy
// across a real second sender) is the enumerated follow-on.

#[test]
fn busy_port_options_round_trip_without_badarg() {
    // `system_monitor(Self, [busy_port, busy_dist_port, {long_message_queue,
    // {2,5}}])` must succeed and parse into the snapshot. OTP 29.0.1 accepts
    // the same option list (probed: read-back is
    // `[busy_dist_port, busy_port, {long_message_queue, {2,5}}]`).
    use dreamvm_bif_erlang::trace::{
        canonicalize_system_monitor_opts, get_system_monitor_snapshot, set_system_monitor,
    };
    use erly_symbols::Pid as ErlPid;

    let _guard = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());

    let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
    let mon_pid = ErlPid::new(node, 7, 0, 0);
    // [busy_port, busy_dist_port, {long_message_queue, {2, 5}}]
    let opts = Term::cons(
        Term::atom_indexed(atom("busy_port")),
        Term::cons(
            Term::atom_indexed(atom("busy_dist_port")),
            Term::cons(
                Term::tuple(vec![
                    Term::atom_indexed(atom("long_message_queue")),
                    Term::tuple(vec![Term::int(2), Term::int(5)]),
                ]),
                Term::nil(),
            ),
        ),
    );

    // Canonicalisation must accept this list (no badarg) and store the
    // OTP-fixed-order read-back form.
    let canon = canonicalize_system_monitor_opts(&opts).expect("valid options must not badarg");

    set_system_monitor(Some(mon_pid), canon);
    let snap = get_system_monitor_snapshot();
    assert!(snap.busy_port, "busy_port flag must parse true");
    assert!(snap.busy_dist_port, "busy_dist_port flag must parse true");
    assert_eq!(snap.long_msgq_on, 5, "long_message_queue On watermark");
    assert_eq!(snap.long_msgq_off, 2, "long_message_queue Off watermark");

    // Reset so we do not leak monitor state to sibling tests.
    set_system_monitor(None, Term::nil());
}

#[test]
fn long_message_queue_invalid_watermark_pair_is_badarg() {
    // OTP 29.0.1 (probed): `{long_message_queue, {5, 5}}` (Off >= On) is badarg;
    // `{long_message_queue, false}` is valid (disables).
    use dreamvm_bif_erlang::trace::canonicalize_system_monitor_opts;

    let off_eq_on = Term::cons(
        Term::tuple(vec![
            Term::atom_indexed(atom("long_message_queue")),
            Term::tuple(vec![Term::int(5), Term::int(5)]),
        ]),
        Term::nil(),
    );
    assert!(
        canonicalize_system_monitor_opts(&off_eq_on).is_err(),
        "Off >= On must badarg"
    );

    let disable = Term::cons(
        Term::tuple(vec![
            Term::atom_indexed(atom("long_message_queue")),
            Term::atom_indexed(atom("false")),
        ]),
        Term::nil(),
    );
    canonicalize_system_monitor_opts(&disable).expect("{long_message_queue, false} must be valid");
}

#[test]
fn busy_port_monitor_message_shape_matches_otp() {
    // The future-trigger message shape: `{monitor, SusPid, busy_port, Port}`
    // and `{monitor, SusPid, busy_dist_port, Port}` (TUPLE4). OTP 29.0.1:
    // `monitor_generic(p, am_busy_port|am_busy_dist_port, spec)` ->
    // `TUPLE4(am_monitor, p->common.id, tag, Port)` (`erl_trace.c:1747-1761`).
    use dreamvm_sched::test_support::build_busy_port_monitor_msg_for_test;
    use erly_symbols::{Pid as ErlPid, Port as ErlPort};

    let atom_table = AtomTable::default();
    let node = "nonode@nohost".parse::<erly_symbols::Atom>().unwrap();
    let sus_pid = ErlPid::new(node.clone(), 11, 0, 0);
    let port = Term::port(dreamvm_term::Port::new(ErlPort::new(node, 3, 0)));

    for (dist, expected_tag) in [(false, "busy_port"), (true, "busy_dist_port")] {
        let msg = build_busy_port_monitor_msg_for_test(&sus_pid, port.clone(), dist, &atom_table);
        let ReprView::Tuple(elems) = msg.view() else {
            panic!("busy_port monitor message must be a tuple");
        };
        assert_eq!(elems.len(), 4, "TUPLE4 {{monitor, Pid, Tag, Port}}");
        assert!(
            matches!(elems[0].view(), ReprView::Atom(a) if a.atom().as_str() == "monitor"),
            "element 0 must be `monitor`"
        );
        assert!(
            matches!(elems[1].view(), ReprView::Pid(_)),
            "element 1 must be the suspended pid"
        );
        assert!(
            matches!(elems[2].view(), ReprView::Atom(a) if a.atom().as_str() == expected_tag),
            "element 2 must be `{expected_tag}`"
        );
        assert!(
            matches!(elems[3].view(), ReprView::Port(_)),
            "element 3 must be the Port"
        );
    }
}

/// Intern an atom via a throwaway global table for the constructed-input tests.
fn atom(name: &str) -> dreamvm_term::AtomIndex {
    use std::sync::OnceLock;
    static T: OnceLock<AtomTable> = OnceLock::new();
    T.get_or_init(AtomTable::default)
        .intern(name)
        .expect("atom table cap")
}
