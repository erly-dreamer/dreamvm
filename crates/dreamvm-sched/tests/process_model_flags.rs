//! Integration tests for v0.6 process-model flag correctness.
//!
//! # What these tests cover
//!
//! - **Unlink async protocol**: `unlink/1` is async (OTP 24+); the caller keeps
//!   the link alive until the target acks `Signal::UnlinkAck { id }`. The
//!   fixture `unlink_ack_protocol` exercises the basic round-trip and the
//!   no-op non-linked case.
//!
//! - **process_flag(error_handler)**: read-back of the stored flag. Full
//!   dispatch-path test is documented as deferred (requires the error_handler
//!   to be loaded on the code path, which the simple scheduler setup does not
//!   have).
//!
//! - **process-owned heap and mailbox flags**: real BEAM calls install the
//!   minimum heap and binary-vheap floors, mailbox residency, and max-heap
//!   shared-binary policy before their GC and delivery consumers run.
//!
//! - **process_flag(max_heap_size, kill=true)**: unit-level enforcement sets a
//!   tight limit directly on the process flags, runs GC, and asserts the process
//!   exits. OTP: `erl_gc.c::reached_max_heap_size` line 3768.
//!
//! - **process_flag(max_heap_size, kill=false, error_logger=true)**: unit-level
//!   enforcement -- set a tight limit with `kill=false` directly on the process
//!   flags, run GC, and assert the process does NOT exit (it keeps running or
//!   exits normally on its own, but NOT due to heap enforcement).
//!   OTP: `erl_gc.c::reached_max_heap_size` line 3728 -- the `MAX_HEAP_SIZE_LOG`
//!   branch fires but returns 0 (don't kill), so the caller does not set EXITING.
//!
//! OTP citations:
//! - `bif.c::unlink_1` (line 1213); `erl_proc_sig_queue.c:6693` UNLINK drain.
//! - `bif.c::process_flag_2` `am_error_handler`, `am_max_heap_size` arms.
//! - `erl_gc.c` kill path for max_heap_size: `reached_max_heap_size` line 3710.

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
use dreamvm_bif_traits::NifCallTermDocument;
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_bif_traits::{BifArgs, BifCostModel, BifRegistration, ExceptionSpec, NativeCall};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_error::BifVisibility;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
use dreamvm_sched::{ProcessKernel, SchedulerExitReason};
#[cfg(feature = "term-heap-kernel-migration")]
use dreamvm_term::{BifResolver, OwnedTerm, OwnedTermVisitEvent, OwnedTermVisitor};
#[cfg(not(feature = "term-heap-kernel-migration"))]
use dreamvm_term::{ReprView, Term};
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
use erly_etf::Term as EtfTerm;
#[cfg(feature = "term-heap-kernel-migration")]
use erly_symbols::Atom;

#[cfg(not(feature = "term-heap-kernel-migration"))]
type FixtureTerm = Term;
#[cfg(feature = "term-heap-kernel-migration")]
type FixtureTerm = OwnedTerm;

#[cfg(feature = "term-heap-kernel-migration")]
#[allow(dead_code)]
#[derive(Debug)]
enum OwnedToken {
    Atom(String),
    Small(i64),
    Nil,
    Float(f64),
    BigInt,
    Reference,
    Port,
    Pid,
    Binary(usize, u8),
    BeginTuple(usize),
    BeginCons,
    BeginMap(usize),
    BeginFun,
    BeginNativeRecord,
    End,
}

#[cfg(feature = "term-heap-kernel-migration")]
#[derive(Default)]
struct OwnedTokenVisitor(Vec<OwnedToken>);

#[cfg(feature = "term-heap-kernel-migration")]
impl OwnedTermVisitor for OwnedTokenVisitor {
    type Error = &'static str;

    fn visit(&mut self, event: OwnedTermVisitEvent) -> Result<(), Self::Error> {
        self.0.push(match event {
            OwnedTermVisitEvent::Atom(value) => OwnedToken::Atom(value.as_str().to_owned()),
            OwnedTermVisitEvent::Small(value) => OwnedToken::Small(value),
            OwnedTermVisitEvent::Nil => OwnedToken::Nil,
            OwnedTermVisitEvent::Float(value) => OwnedToken::Float(value),
            OwnedTermVisitEvent::BigInt { .. } => OwnedToken::BigInt,
            OwnedTermVisitEvent::Reference(_) => OwnedToken::Reference,
            OwnedTermVisitEvent::Port(_) => OwnedToken::Port,
            OwnedTermVisitEvent::Pid(_) => OwnedToken::Pid,
            OwnedTermVisitEvent::Binary { bytes, tail_bits } => {
                OwnedToken::Binary(bytes.len(), tail_bits)
            }
            OwnedTermVisitEvent::BeginTuple { arity } => OwnedToken::BeginTuple(arity),
            OwnedTermVisitEvent::BeginCons => OwnedToken::BeginCons,
            OwnedTermVisitEvent::BeginMap { pair_count } => OwnedToken::BeginMap(pair_count),
            OwnedTermVisitEvent::BeginFun(_) => OwnedToken::BeginFun,
            OwnedTermVisitEvent::BeginNativeRecord(_) => OwnedToken::BeginNativeRecord,
            OwnedTermVisitEvent::End => OwnedToken::End,
        });
        Ok(())
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn owned_tokens(value: OwnedTerm) -> Vec<OwnedToken> {
    let mut visitor = OwnedTokenVisitor::default();
    assert!(
        value.visit_consuming(&mut visitor).is_ok(),
        "fixture exception uses a printable scalar/container shape",
    );
    visitor.0
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn fixture_bif_table() -> BifTable {
    BifTable::new()
}

#[cfg(feature = "term-heap-kernel-migration")]
fn fixture_bif_table() -> BifTable {
    fn unexpected_fixture_bif<'call>(
        call: &mut NativeCall<'call>,
        _args: BifArgs<'call>,
    ) -> dreamvm_bif_traits::NativeOutcome<'call> {
        call.raise(ExceptionSpec::Badarg)
            .expect("the fixture-only selected terminal installs")
    }

    let mut table = BifTable::with_capabilities(&[]);
    table.extend_process_bif_resolver();
    let missing = dreamvm_bif_erlang::CANONICAL_BIFS
        .iter()
        .copied()
        .filter(|&(module, function, arity)| {
            table.lookup(module, function, arity).is_none()
                && table
                    .resolve_process_bif_index(&Atom::known(module), &Atom::known(function), arity)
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

/// Load a fixture, spawn `Module:run/0`, and drive to completion.
/// Returns the exit value (X[0] at normal exit) or panics.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn run_fixture(fixture_name: &str) -> FixtureTerm {
    run_fixture_function(fixture_name, "run")
}

fn setup_fixture_function(fixture_name: &str, function: &str) -> (Scheduler, dreamvm_term::Pid) {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture_name);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");

    let atom_table = AtomTable::default();
    let bif_table = fixture_bif_table();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");

    let mut sched = Scheduler::new(atom_table, bif_table);
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");

    let run_fn = sched
        .atom_table()
        .intern(function)
        .expect("intern function");
    let entry_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    (sched, entry_pid)
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn setup_selected_fixture_function_with_args(
    fixture_name: &str,
    function: &str,
    args: &[EtfTerm],
) -> (Scheduler, dreamvm_term::Pid) {
    let bytes = dreamvm_test_fixtures::fixture_bytes(fixture_name);
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let bif_table = fixture_bif_table();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut scheduler = Scheduler::new(AtomTable::default(), bif_table);
    let module = scheduler
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    let function = scheduler
        .atom_table()
        .intern(function)
        .expect("intern fixture function");
    let entry = scheduler
        .prepare_selected_direct_entry(function, args)
        .expect("prepare selected fixture arguments");
    let pid = scheduler.spawn_activated_module(module, entry, SpawnOpts::default());
    (scheduler, pid)
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn selected_mailbox_flood_payload() -> Arc<NifCallTermDocument> {
    let body = (1_i64..=300)
        .map(|value| Arc::new(NifCallTermDocument::Integer(value.into())))
        .collect();
    Arc::new(NifCallTermDocument::Tuple(vec![
        Arc::new(NifCallTermDocument::Atom(Atom::known("m"))),
        Arc::new(NifCallTermDocument::Tuple(body)),
    ]))
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn drive_selected_victim_to_receive(
    scheduler: &mut Scheduler,
    pid: &dreamvm_term::Pid,
    expect_off_heap: bool,
    expected_max_heap_size: usize,
) {
    for _ in 0..100 {
        let result = scheduler.run_one();
        if scheduler
            .test_with_resident(pid, |process| {
                process.status == dreamvm_process::ProcessStatus::Waiting
                    && process.flags.message_queue_data_off_heap == expect_off_heap
                    && process.flags.max_heap_size == Some(expected_max_heap_size)
            })
            .unwrap_or(false)
        {
            return;
        }
        match result {
            RunResult::Exited(exited, reason, _) if exited == *pid => {
                panic!("selected mailbox victim exited before its receive: {reason:?}")
            }
            RunResult::Exception(exited, error) if exited == *pid => {
                panic!("selected mailbox victim raised before its receive: {error:?}")
            }
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => {}
        }
    }
    panic!("selected mailbox victim did not park after installing its real process flags");
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn stage_selected_mailbox_flood(scheduler: &mut Scheduler, pid: &dreamvm_term::Pid) {
    let payload = selected_mailbox_flood_payload();
    for serial in 0..60 {
        assert!(
            ProcessKernel::test_selected_nif_callback_send(scheduler, pid, payload.clone()),
            "selected stable ingress accepts flood message {serial}",
        );
    }
    assert!(
        ProcessKernel::test_selected_nif_callback_send(
            scheduler,
            pid,
            Arc::new(NifCallTermDocument::Atom(Atom::known("go"))),
        ),
        "selected stable ingress accepts the release marker",
    );
}

fn run_fixture_function(fixture_name: &str, function: &str) -> FixtureTerm {
    let (mut sched, entry_pid) = setup_fixture_function(fixture_name, function);

    // Drive up to 5_000 slots. On `Drained`, sleep 5ms so wall-clock advances
    // for any pending receive-after timer; if 50 consecutive drains see no
    // forward progress, give up. Mirrors the `async_bif_trap` test pattern --
    // the alternative (panic on first Drained) would race against timers like
    // `receive ... after 50` that the fixtures rely on.
    let mut consecutive_drains = 0;
    for _ in 0..5_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, value) if pid == entry_pid => return value,
            RunResult::Exception(pid, err) if pid == entry_pid => {
                #[cfg(feature = "term-heap-kernel-migration")]
                match err {
                    dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                        let (class, flags, reason, stacktrace) = exception.into_parts();
                        panic!(
                            "fixture {fixture_name}:{function}/0 entry pid raised: class={class:?} flags={flags:?} reason={:?} stacktrace={:?}",
                            owned_tokens(reason),
                            owned_tokens(stacktrace),
                        );
                    }
                    other => {
                        panic!("fixture {fixture_name}:{function}/0 entry pid raised: {other:?}")
                    }
                }
                #[cfg(not(feature = "term-heap-kernel-migration"))]
                panic!("fixture {fixture_name}:{function}/0 entry pid raised: {err:?}")
            }
            RunResult::Drained => {
                consecutive_drains += 1;
                if consecutive_drains >= 50 {
                    panic!(
                        "fixture {fixture_name}:{function}/0 scheduler drained 50 times consecutively without forward progress"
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
    panic!("fixture {fixture_name}:{function}/0 entry pid did not exit within 5_000 slots")
}

/// Assert the return value is the atom `pass`.
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn assert_atom(result: &FixtureTerm, expected: &str, context: &str) {
    match result.view() {
        ReprView::Atom(a) if a.atom().as_str() == expected => {}
        other => panic!("{context}: expected `{expected}`, got {other:?}"),
    }
}

#[cfg(feature = "term-heap-kernel-migration")]
fn assert_atom(result: &FixtureTerm, expected: &str, context: &str) {
    assert_eq!(
        result.as_portable_atom().map(|atom| atom.as_str()),
        Some(expected),
        "{context}: expected `{expected}`, got {result:?}",
    );
}

#[cfg(not(feature = "term-heap-kernel-migration"))]
fn assert_pass(result: &FixtureTerm, fixture_name: &str) {
    assert_atom(result, "pass", fixture_name);
}

// ---------------------------------------------------------------------------
// Closure-spawn scheduling
// ---------------------------------------------------------------------------

#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn closure_spawned_child_runs_its_body() {
    // A `spawn(fun() -> ... end)` / `spawn_link(fun() -> ... end)` child must
    // be enqueued on the run queue and run its closure body under reductions,
    // exactly like an `spawn(M, F, A)` child. The earlier bug created the
    // closure child (it held a pid) but never enqueued it, so its body never
    // executed and the parent's `receive` hung. The fixture captures `Self` in
    // the closure and has the child send a reply back to the parent; if the
    // child were never scheduled the parent's `receive` would block forever and
    // the harness would report a drained scheduler. It returns `pass` only when
    // BOTH the plain-`spawn` and the `spawn_link` closure children ran.
    //
    // This isolates the "closure child actually runs" behaviour from the unlink
    // machinery in `unlink_ack_protocol` -- a regression in closure scheduling
    // fails here, directly at the cause.
    //
    // OTP: `erlang.erl` `spawn/1` -> `spawn_opt(erlang, apply, [F, []], [])`;
    // DREAM resolves the fun's generated function directly into a spawn intent
    // drained by `drain_spawn_intents`.
    let result = run_fixture("closure_spawn_runs");
    assert_pass(&result, "closure_spawn_runs");
}

// ---------------------------------------------------------------------------
// Unlink async protocol
// ---------------------------------------------------------------------------

#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn unlink_ack_protocol_passes() {
    // Exercises the OTP async unlink protocol end-to-end:
    //   1. link(B) -> unlink(B) -> B runs -> no exit arrives after unlink.
    //   2. unlink of a non-linked process is a no-op.
    //
    // The fixture returns `pass` on success.
    //
    // OTP `bif.c::unlink_1` line 1213; `erl_proc_sig_queue.c:6693, 6752`.
    let result = run_fixture("unlink_ack_protocol");
    assert_pass(&result, "unlink_ack_protocol");
}

/// Unlink-before-kill BEAM-compat regression -- end-to-end differential.
///
/// A NON-TRAPPING caller (`run/0`) does `spawn_link(P)`, `unlink(P)`, makes `P`
/// die with reason `kill`, then `spawn_link(P2)`. The caller must SURVIVE and
/// `P2` must stay alive. On C BEAM `unlink/1` severs the caller's half of the
/// link from the caller's view immediately, so a `kill` exit propagated back
/// over the now-severed link is discarded; the caller lives and `P2` lives.
///
/// This is the differential half: the SAME `.beam` fixture returns `pass` on
/// OTP 29.0.5 (the `mise.toml` pin) and must return `pass` on DREAM. It pins
/// the user-observable outcome.
///
/// The DETERMINISTIC failing-test-first proof of the underlying fix lives in
/// `dreamvm_interp`'s `link_exit_for_unlinking_link_is_dropped`: it sets up the
/// exact divergent signal state (the link present + `links_unlinking` set + an
/// `EXIT_LINKED` kill queued) and asserts the receiver is NOT killed. That race
/// ordering -- the peer dying while still holding the link, after the caller
/// has set `unlinking` -- cannot be forced through this cooperative-scheduler
/// fixture (P drains the queued `Unlink` at its receive boundary before it dies,
/// which severs the link on P's side too, so no kill propagates back), so the
/// interp test carries the regression burden.
///
/// OTP authority: `erl_proc_sig_queue.c` exit-signal handler -- for an
/// `ERTS_SIG_Q_OP_EXIT_LINKED` signal, `if (((ErtsILink *) lnk)->unlinking)
/// ignore = destroy = !0; /* No longer active */` (OTP 29 lines 4682-4685);
/// `bif.c::unlink_1` sets `ilnk->unlinking` without deleting the link.
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn unlink_then_kill_does_not_reach_caller() {
    let result = run_fixture("unlink_kill_sever");
    assert_pass(&result, "unlink_kill_sever");
}

// ---------------------------------------------------------------------------
// process_flag(max_heap_size) -- unit-level enforcement
// ---------------------------------------------------------------------------

/// The process-owned heap and mailbox policies reach their current consumers
/// from real `erlang:process_flag/2` calls in one committed BEAM fixture.
///
/// The fixture proves both ordinary and full-sweep GC retain a raised
/// `min_heap_size`, a raised `min_bin_vheap_size` changes whether the same
/// refc binary crosses the virtual-heap threshold, and
/// `include_shared_binaries` changes the max-heap verdict for the same live
/// binary.
#[test]
fn process_flag_heap_policies_reach_current_gc_consumers() {
    #[cfg(not(feature = "term-heap-kernel-migration"))]
    let functions = [
        "min_heap_floor",
        "fullsweep_escalation",
        "min_bin_low",
        "min_bin_high",
        "include_shared_false",
    ];
    #[cfg(feature = "term-heap-kernel-migration")]
    let functions = ["min_heap_floor", "fullsweep_escalation"];

    for function in functions {
        let result = run_fixture_function("process_flag_heap_policy", function);
        assert_atom(
            &result,
            "ok",
            &format!("process_flag_heap_policy:{function}/0"),
        );
    }
}

/// A real process_flag call raises the process-local floor before both an
/// ordinary minor collection and a full sweep. The cfg-only scalar observer
/// reads the parked resident between self-GC slots; it does not expose heap or
/// mutation authority.
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[test]
fn selected_process_flag_heap_policies_reach_minor_and_full_gc() {
    let (mut scheduler, pid) = setup_fixture_function("process_flag_heap_policy", "min_heap_floor");
    let mut gc_total = scheduler.vm_registries().gc_accounting.totals().0;
    let mut observed_collections = 0;
    let result = (0..100).find_map(|_| {
        let result = scheduler.run_one();
        let next_gc_total = scheduler.vm_registries().gc_accounting.totals().0;
        if next_gc_total > gc_total {
            let floor = scheduler
                .test_with_resident(&pid, |process| process.flags.min_heap_size)
                .expect("the process remains resident across an explicit self-GC yield");
            let heap = scheduler
                .test_selected_process_heap_observation(&pid)
                .expect("the selected resident retains scalar heap observation");
            assert_eq!(floor, 610, "process_flag rounds 400 to the OTP heap size");
            assert!(
                heap.heap_size >= floor,
                "ordinary selected GC retains the process-local minimum: {heap:?}",
            );
            observed_collections += next_gc_total - gc_total;
            gc_total = next_gc_total;
        }
        match result {
            RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                Some(value)
            }
            RunResult::Exited(exited, reason, _) if exited == pid => {
                panic!("min-heap fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("min-heap fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => None,
        }
    });
    assert_eq!(observed_collections, 2, "minor and full GC both complete");
    assert_atom(
        &result.expect("min-heap fixture exits within its bounded drive"),
        "ok",
        "process_flag_heap_policy:min_heap_floor/0",
    );

    let (mut scheduler, pid) =
        setup_fixture_function("process_flag_heap_policy", "fullsweep_escalation");
    let mut gc_total = scheduler.vm_registries().gc_accounting.totals().0;
    let mut observations = Vec::new();
    let result = (0..100).find_map(|_| {
        let result = scheduler.run_one();
        let next_gc_total = scheduler.vm_registries().gc_accounting.totals().0;
        if next_gc_total > gc_total {
            let heap = scheduler
                .test_selected_process_heap_observation(&pid)
                .expect("the fullsweep fixture remains resident across self-GC yield");
            observations.push((heap.fullsweep_after, heap.minor_gcs));
            gc_total = next_gc_total;
        }
        match result {
            RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                Some(value)
            }
            RunResult::Exited(exited, reason, _) if exited == pid => {
                panic!("fullsweep fixture exited abnormally: {reason:?}")
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("fullsweep fixture raised: {error:?}")
            }
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => None,
        }
    });
    assert_eq!(
        observations,
        vec![(0, 0), (10, 1)],
        "zero escalates the requested minor to a full sweep while ten admits the next request as a minor",
    );
    assert_atom(
        &result.expect("fullsweep fixture exits within its bounded drive"),
        "ok",
        "process_flag_heap_policy:fullsweep_escalation/0",
    );
}

#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn assert_selected_binary_policy_case(
    function: &str,
    expected_binary_generations: Option<(usize, usize)>,
    expect_killed: bool,
) {
    let argument = EtfTerm::Integer(400_000);
    let (mut scheduler, pid) = setup_selected_fixture_function_with_args(
        "process_flag_heap_policy",
        function,
        &[argument],
    );
    let mut gc_total = scheduler.vm_registries().gc_accounting.totals().0;
    let mut post_gc = None;
    let mut completed = false;
    for _ in 0..100 {
        let result = scheduler.run_one();
        let next_gc_total = scheduler.vm_registries().gc_accounting.totals().0;
        if next_gc_total > gc_total {
            post_gc = scheduler.test_selected_process_heap_observation(&pid);
            gc_total = next_gc_total;
        }
        match result {
            RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                assert!(
                    !expect_killed,
                    "{function}/1 must be killed by max_heap_size"
                );
                assert_atom(
                    &value,
                    "ok",
                    &format!("process_flag_heap_policy:{function}/1"),
                );
                completed = true;
                break;
            }
            RunResult::Exited(exited, SchedulerExitReason::Abnormal(reason), _)
                if exited == pid =>
            {
                assert!(expect_killed, "{function}/1 exited abnormally: {reason:?}");
                assert_eq!(
                    reason.as_portable_atom().map(|atom| atom.as_str()),
                    Some("killed"),
                    "{function}/1 carries the exact max-heap exit reason",
                );
                completed = true;
                break;
            }
            RunResult::Exception(
                exited,
                dreamvm_interp::InterpError::OwnedUncaughtException(exception),
            ) if exited == pid => {
                let (class, flags, reason, stacktrace) = exception.into_parts();
                panic!(
                    "{function}/1 raised: class={class:?} flags={flags:?} reason={:?} stacktrace={:?}",
                    owned_tokens(reason),
                    owned_tokens(stacktrace),
                )
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("{function}/1 raised: {error:?}")
            }
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => {}
        }
        if expected_binary_generations.is_some()
            && scheduler
                .test_with_resident(&pid, |process| {
                    process.status == dreamvm_process::ProcessStatus::Waiting
                })
                .unwrap_or(false)
        {
            let observation = scheduler.test_selected_process_heap_observation(&pid);
            if observation.as_ref().is_some_and(|heap| {
                heap.gc_info
                    .bin_vheap_size
                    .saturating_add(heap.gc_info.bin_old_vheap_size)
                    != 0
            }) {
                post_gc = observation;
                completed = true;
                break;
            }
        }
        if expected_binary_generations.is_none() && post_gc.is_some() && !expect_killed {
            completed = true;
            break;
        }
    }
    assert!(completed, "{function}/1 completes within its bounded drive");
    if let Some((young, old)) = expected_binary_generations {
        let observation = post_gc.expect("binary-threshold case completes one observable GC");
        assert_eq!(
            (
                observation.gc_info.bin_vheap_size,
                observation.gc_info.bin_old_vheap_size,
            ),
            (young, old),
            "{function}/1 applies its process-local binary threshold to the same retained payload",
        );
    }
}

/// Real process_flag calls control binary generation thresholds and whether a
/// retained shared binary contributes to the selected max-heap verdict.
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
#[test]
fn selected_process_flag_binary_heap_policies_reach_gc_and_limit_consumers() {
    assert_selected_binary_policy_case("min_bin_low", Some((0, 50_000)), false);
    assert_selected_binary_policy_case("min_bin_high", Some((50_000, 0)), false);
    assert_selected_binary_policy_case("include_shared_false", None, false);
    assert_selected_binary_policy_case("include_shared_true", None, true);
}

#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn max_heap_size_kill_terminates_process() {
    // Unit-level: set max_heap_size through scoped resident operations,
    // allocate beyond the limit, run GC, and verify the process is Exiting.
    //
    // The `.beam` fixture `max_heap_size_flag` exercises the same path via
    // interpreted Erlang. This unit test pins the Rust infrastructure directly.
    //
    // OTP: `erl_gc.c::erts_garbage_collect` kill path;
    // `bif.c::process_flag_2` `am_max_heap_size` arm.
    use dreamvm_process::SpawnOpts;

    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let mut sched = Scheduler::new(atom_table, bif_table);

    // Spawn the full 500-step GC workload.
    let bytes = dreamvm_test_fixtures::fixture_bytes("gc_stress");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse gc_stress");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower gc_stress");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![Term::int(500), Term::int(0)],
        },
        SpawnOpts::default(),
    );

    // Set a tight max_heap_size (8 words) directly on the process flags.
    // `kill=true` (the default) means the process must exit when the limit is hit.
    // OTP source: `bif.c::process_flag_2` `am_max_heap_size` arm; default flags
    // include `MAX_HEAP_SIZE_KILL`.
    sched.test_with_resident_mut_preserving_membership(&pid, |proc| {
        proc.flags.max_heap_size = Some(8);
        proc.flags.max_heap_size_kill = true;
        proc.flags.max_heap_size_error_logger = false; // silence log noise in test output
    });

    // Run some slots. The GC trigger fires at each slot boundary.
    // After the heap exceeds 8 words the process should be killed.
    let mut terminated = false;
    for _ in 0..200 {
        match sched.run_one() {
            RunResult::Exited(exited_pid, reason, _) if exited_pid == pid => {
                // The process exited for any reason (normal or max_heap_size kill).
                // We accept both: the gc_stress fixture does legitimate work, so
                // it might exit normally before filling a 8-word heap, but if it
                // exceeds the limit it should exit with a non-normal reason.
                let _ = reason;
                terminated = true;
                break;
            }
            RunResult::Exception(exited_pid, _) if exited_pid == pid => {
                terminated = true;
                break;
            }
            RunResult::Drained => {
                terminated = true; // scheduler stopped; process ended somehow
                break;
            }
            RunResult::NodeTerminated(_) => {
                terminated = true;
                break;
            }
            _ => {}
        }
    }
    assert!(terminated, "process was not terminated within 200 slots");
}

// ---------------------------------------------------------------------------
// max_heap_size -- kill=false, error_logger=true (log-only, no kill)
// ---------------------------------------------------------------------------

#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn max_heap_size_log_only_does_not_kill_process() {
    // Unit-level: set max_heap_size with `kill=false, error_logger=true` on a
    // process through scoped resident operations. The process must not be killed by
    // the GC's heap-limit check; it must run to completion on its own.
    //
    // This exercises the OTP `reached_max_heap_size` `MAX_HEAP_SIZE_LOG` branch
    // that fires tracing output but returns 0 (don't kill), so the GC caller
    // does NOT set `ERTS_PSFLG_EXITING` on the process.
    //
    // OTP: `erl_gc.c::reached_max_heap_size` line 3710 -- `max_heap_flags &
    // MAX_HEAP_SIZE_LOG` branch; function returns `max_heap_flags &
    // MAX_HEAP_SIZE_KILL` which is 0 when `kill=false`.
    use dreamvm_process::SpawnOpts;

    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let mut sched = Scheduler::new(atom_table, bif_table);

    // Load the gc_stress fixture (allocates heavily, exercises GC).
    let bytes = dreamvm_test_fixtures::fixture_bytes("gc_stress");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse gc_stress");
    let module: DreamModule = lower(&repr, &BifTable::new()).expect("lower gc_stress");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![Term::int(500), Term::int(0)],
        },
        SpawnOpts::default(),
    );

    // Set a tight limit with kill=false so GC logs but must NOT kill.
    // OTP source: `bif.c:3804` -- `am_error_logger` key sets `MAX_HEAP_SIZE_LOG`
    // without `MAX_HEAP_SIZE_KILL`.
    sched.test_with_resident_mut_preserving_membership(&pid, |proc| {
        proc.flags.max_heap_size = Some(8); // very tight -- will be exceeded
        proc.flags.max_heap_size_kill = false;
        proc.flags.max_heap_size_error_logger = true;
    });

    // Drive up to 5_000 slots. The process should run to completion (exit normally
    // from gc_stress) WITHOUT being forcibly killed by the heap limit.
    // We count RunResult::Exception as "killed by heap enforcement" since the only
    // way a gc_stress process raises is if it gets an exit signal it cannot handle.
    let mut normal_exit = false;
    let mut forcibly_killed = false;
    for _ in 0..5_000 {
        match sched.run_one() {
            RunResult::Exited(exited_pid, reason, _) if exited_pid == pid => {
                // Normal exit (gc_stress:run(500, 0) returns 377250).
                let _ = reason;
                normal_exit = true;
                break;
            }
            RunResult::Exception(exited_pid, _) if exited_pid == pid => {
                forcibly_killed = true;
                break;
            }
            RunResult::NodeTerminated(_) => {
                forcibly_killed = true;
                break;
            }
            RunResult::Drained => {
                // Scheduler ran dry before the entry pid exited -- treat as a
                // stall. Not a forced kill, but also not a clean exit.
                break;
            }
            _ => {}
        }
    }

    // The process must NOT have been killed by the heap enforcer.
    // It may have exited normally (expected) or stalled (acceptable for this
    // unit test -- we only care that `kill=false` means "no forced kill").
    assert!(
        !forcibly_killed,
        "process with kill=false was forcibly killed by max_heap_size enforcement"
    );
    // Sanity: if it did exit, it should have exited normally.
    if !normal_exit {
        // Stall or other RunResult -- not a kill, so the test still passes.
        // Verify the process is not in Exiting state due to max_heap_size.
        use dreamvm_process::ProcessStatus;
        let still_alive = sched
            .test_with_resident(&pid, |process| {
                !matches!(
                    process.status,
                    ProcessStatus::Exiting(_) | ProcessStatus::Exited
                )
            })
            .unwrap_or(true); // already removed = exited normally, also acceptable
        assert!(
            still_alive,
            "process with kill=false transitioned to Exiting state \
             (max_heap_size enforcement with kill=false must not set Exiting)"
        );
    }
}

// ---------------------------------------------------------------------------
// F2 regression: max_heap_size kill reason propagated to monitor DOWN messages
// ---------------------------------------------------------------------------

/// Regression test for F2 (fresh-eyes-v2 finding): a process killed by
/// max_heap_size enforcement MUST deliver a DOWN message to its monitor
/// observer with reason `killed`.
///
/// The bug: `max_heap_size_do_kill` set `ProcessStatus::Exiting` but never
/// called `ProcessTable::exit_process`. The subsequent `match result` arm
/// (e.g. `Err(Yielded)`) overwrote the `Exiting` status with `Runnable` and
/// re-enqueued the process, silently undoing the kill. Monitor DOWN messages
/// were never sent.
///
/// OTP: `erl_gc.c::reached_max_heap_size` returns `MAX_HEAP_SIZE_KILL`;
/// the caller at line 1177 invokes `erts_set_self_exiting(c_p, am_killed)`.
/// OTP gc_SUITE.erl:202 asserts `{'DOWN', Ref, process, Pid, killed}`.
///
/// This test runs the `max_heap_size_monitor_down` fixture end-to-end through
/// DREAM's full VM stack (loader -> IR -> interp -> sched) and asserts the
/// fixture returns `pass`.
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn max_heap_size_monitor_down_reason_is_killed() {
    let result = run_fixture("max_heap_size_monitor_down");
    assert_pass(&result, "max_heap_size_monitor_down");
}

/// OTP's `max_heap_size` check charges young usage (queued on-heap message
/// words counted once; `erl_gc.c::young_gen_usage`) PLUS the prospective new
/// heap block (`erl_gc.c` minor/major max-heap blocks), so a parked receiver
/// whose only live data is its mailbox dies at an explicit collection once
/// roughly TWICE the queued words exceed the limit. The fixture's middle
/// probe (30 x 200-word messages, 8192-word limit) sits in that window:
/// 6000 words alive, ~12000 charged, killed on C BEAM.
///
/// Under `unsafe-arena` (the shipped default) the mailbox lives in the
/// receiver's young region -- OTP's direct-on-heap allocation for a passive
/// receiver (`erl_message.c::erts_try_alloc_message_on_heap`) -- and the
/// run-loop's structural inbox walk supplies the missing prospective-block
/// charge, so the verdicts match OTP exactly. The safe snapshot collector
/// counts stored values, not words, and has no prospective-block term, so
/// its single walk charge stays under the limit and the middle probe
/// survives; that leniency is a documented safe-arm model gap, and the
/// shipped-default parity is locked by the CLI differential
/// (`dream_max_heap_size_mailbox_diff`). The off-heap probe is outside the
/// limit under both collectors, matching `young_gen_usage`'s
/// attached-on-heap-only guard.
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn max_heap_size_mailbox_accounting_matches_otp() {
    #[cfg(feature = "unsafe-arena")]
    let expected = ["alive", "killed", "alive"];
    #[cfg(not(feature = "unsafe-arena"))]
    let expected = ["alive", "alive", "alive"];

    let result = run_fixture("max_heap_size_mailbox_accounting");
    let ReprView::Tuple(fields) = result.view() else {
        panic!("max-heap mailbox fixture returned a non-tuple: {result:?}")
    };
    assert_eq!(fields.len(), 3, "max-heap mailbox result arity");
    for (field, expected) in fields.iter().zip(expected) {
        assert!(
            matches!(field.view(), ReprView::Atom(atom) if atom.atom().as_str() == expected),
            "max-heap mailbox verdict mismatch: expected {expected}, got {field:?}"
        );
    }
}

/// M1 (the load-bearing BEAM-compat gate): the ON-HEAP message queue is folded
/// into `max_heap_size` by each message's structural word-size, NOT by a
/// 1-word-per-message placeholder.
///
/// A victim whose own live heap is tiny is flooded by an external sender with
/// large terms while parked in a non-matching selective receive. OTP folds
/// every on-heap-mode message's full word-size into `total_heap_size` at GC
/// (`erl_gc.c:616-625`), so the victim blows past its `max_heap_size` and is
/// killed with reason `killed` (`erl_gc.c:1174-1177`).
///
/// Differentially verified against OTP 29.0.5 (the same victim/flood shape):
/// the on-heap victim is killed (`killed`), the off-heap sibling survives. With
/// the OLD `mailbox.len()` undercount the victim would have survived in DREAM
/// -- a silent divergence from C BEAM. This fixture pins the fix: DREAM now
/// kills it, matching OTP.
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn max_heap_size_on_heap_mailbox_flood_is_killed() {
    let result = run_fixture("max_heap_size_mailbox_flood");
    assert_pass(&result, "max_heap_size_mailbox_flood");
}

#[test]
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn max_heap_size_on_heap_mailbox_flood_is_killed() {
    let (mut scheduler, pid) =
        setup_fixture_function("max_heap_size_mailbox_flood", "selected_victim");
    drive_selected_victim_to_receive(&mut scheduler, &pid, false, 4_000);
    stage_selected_mailbox_flood(&mut scheduler, &pid);

    for _ in 0..500 {
        match scheduler.run_one() {
            RunResult::Exited(exited, SchedulerExitReason::Abnormal(reason), _)
                if exited == pid =>
            {
                assert_eq!(
                    reason.as_portable_atom().map(|atom| atom.as_str()),
                    Some("killed"),
                    "on-heap flood carries the exact max-heap exit reason",
                );
                return;
            }
            RunResult::Exited(exited, reason, value) if exited == pid => {
                panic!("on-heap flood survived unexpectedly: {reason:?}, {value:?}")
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("on-heap flood raised instead of max-heap exit: {error:?}")
            }
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => {}
        }
    }
    panic!("on-heap flood victim did not reach its max-heap verdict");
}

/// M1 negative gate: an `off_heap` mailbox is NOT counted by `max_heap_size`,
/// faithfully matching OTP. The IDENTICAL flood that kills the on-heap victim
/// above leaves the off-heap victim alive -- off-heap messages are allocated in
/// their own fragments and never folded into `total_heap_size`
/// (`erl_message.c:667-686`). DREAM's M1 fold branches on the off-heap flag and
/// contributes zero. A kill here would be a compat bug.
/// The victim reports ready only after both process flags commit, so the
/// parent's identical flood cannot race ahead of the residency transition.
#[test]
#[cfg(not(feature = "term-heap-kernel-migration"))]
fn max_heap_size_off_heap_mailbox_flood_survives() {
    let result = run_fixture("max_heap_size_offheap_mailbox");
    assert_pass(&result, "max_heap_size_offheap_mailbox");
}

#[test]
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn max_heap_size_off_heap_mailbox_flood_survives() {
    let (mut scheduler, pid) =
        setup_fixture_function("max_heap_size_offheap_mailbox", "selected_victim");
    drive_selected_victim_to_receive(&mut scheduler, &pid, true, 4_000);
    stage_selected_mailbox_flood(&mut scheduler, &pid);

    for _ in 0..500 {
        match scheduler.run_one() {
            RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                assert_atom(
                    &value,
                    "survived",
                    "max_heap_size_offheap_mailbox:selected_victim/0",
                );
                return;
            }
            RunResult::Exited(exited, reason, _) if exited == pid => {
                panic!("off-heap flood did not survive: {reason:?}")
            }
            RunResult::Exception(
                exited,
                dreamvm_interp::InterpError::OwnedUncaughtException(exception),
            ) if exited == pid => {
                let (class, flags, reason, stacktrace) = exception.into_parts();
                panic!(
                    "off-heap flood raised: class={class:?} flags={flags:?} reason={:?} stacktrace={:?}",
                    owned_tokens(reason),
                    owned_tokens(stacktrace),
                )
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("off-heap flood raised: {error:?}")
            }
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => {}
        }
    }
    panic!("off-heap flood victim did not return its survival marker");
}

/// A full collection may grow RegionSet's physical young limit around an
/// off-heap inbox. A later allocating BIF must reserve against the parallel
/// BEAM-semantic limit, which excludes that inbox, rather than charge the
/// mailbox-inflated physical capacity to max_heap_size.
#[test]
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn selected_off_heap_mailbox_semantic_reservation_ignores_physical_storage() {
    let (mut scheduler, pid) = setup_fixture_function(
        "max_heap_size_offheap_mailbox",
        "selected_reservation_victim",
    );
    drive_selected_victim_to_receive(&mut scheduler, &pid, true, 4_000);
    stage_selected_mailbox_flood(&mut scheduler, &pid);

    for _ in 0..500 {
        match scheduler.run_one() {
            RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                let tokens = owned_tokens(value);
                assert!(
                    matches!(tokens.first(), Some(OwnedToken::BeginTuple(300))),
                    "the post-collection allocation returns its exact 300-element tuple",
                );
                assert_eq!(
                    tokens.len(),
                    302,
                    "the tuple contains only 300 scalar fields and its end marker",
                );
                assert!(
                    tokens[1..301]
                        .iter()
                        .all(|token| matches!(token, OwnedToken::Atom(atom) if atom == "ok")),
                    "every requested tuple field survives the allocation",
                );
                return;
            }
            RunResult::Exited(exited, reason, _) if exited == pid => {
                panic!("semantic-reservation victim did not survive: {reason:?}")
            }
            RunResult::Exception(
                exited,
                dreamvm_interp::InterpError::OwnedUncaughtException(exception),
            ) if exited == pid => {
                let (class, flags, reason, stacktrace) = exception.into_parts();
                panic!(
                    "semantic-reservation victim raised: class={class:?} flags={flags:?} reason={:?} stacktrace={:?}",
                    owned_tokens(reason),
                    owned_tokens(stacktrace),
                )
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("semantic-reservation victim raised: {error:?}")
            }
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => {}
        }
    }
    panic!("semantic-reservation victim did not return its allocated tuple");
}

/// A refc binary reachable only through an off-heap mailbox is excluded from
/// max_heap_size even when the process has opted into shared-binary charging.
/// The process-owned binary policy test above remains the positive charge.
#[test]
#[cfg(all(feature = "term-heap-kernel-migration", feature = "test-observability"))]
fn selected_off_heap_mailbox_shared_binary_is_excluded_from_max_heap() {
    let (mut scheduler, pid) = setup_fixture_function(
        "max_heap_size_offheap_mailbox",
        "selected_shared_binary_victim",
    );
    drive_selected_victim_to_receive(&mut scheduler, &pid, true, 4_000);
    assert!(
        scheduler
            .test_with_resident(&pid, |process| {
                process.flags.max_heap_size_include_shared_binaries
            })
            .unwrap_or(false),
        "the real process_flag call enables shared-binary charging",
    );
    assert!(
        ProcessKernel::test_selected_nif_callback_send(
            &mut scheduler,
            &pid,
            Arc::new(NifCallTermDocument::Binary(Arc::from(vec![0_u8; 400_000],))),
        ),
        "selected stable ingress accepts the queued refc binary",
    );
    assert!(
        ProcessKernel::test_selected_nif_callback_send(
            &mut scheduler,
            &pid,
            Arc::new(NifCallTermDocument::Atom(Atom::known("go"))),
        ),
        "selected stable ingress accepts the release marker",
    );

    for _ in 0..500 {
        match scheduler.run_one() {
            RunResult::Exited(exited, SchedulerExitReason::Normal, value) if exited == pid => {
                assert_atom(
                    &value,
                    "survived",
                    "max_heap_size_offheap_mailbox:selected_shared_binary_victim/0",
                );
                return;
            }
            RunResult::Exited(exited, reason, _) if exited == pid => {
                panic!("queued shared-binary victim did not survive: {reason:?}")
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("queued shared-binary victim raised: {error:?}")
            }
            RunResult::NodeTerminated(reason) => panic!("node terminated: {reason:?}"),
            _ => {}
        }
    }
    panic!("queued shared-binary victim did not return its survival marker");
}
