//! Differential trace oracle for trace-event COMPLETENESS (observability O2).
//!
//! O2 lands three trace-surface gaps on top of O1's match-spec evaluation:
//!
//!   1. **Procs sub-events** -- `register` / `unregister` / `link` / `unlink`
//!      (beyond the `spawn` / `exit` pair O1 already emitted).
//!   2. **Timestamp flags** -- `timestamp` / `monotonic_timestamp` /
//!      `strict_monotonic_timestamp` turn every event into the `{trace_ts, ...,
//!      Timestamp}` 5-tuple shape.
//!   3. **Scheduler events** -- the `running` flag emits `{trace, Pid, in|out,
//!      MFA}` at the slot schedule-in / schedule-out boundaries.
//!
//! ## Why this is a real-`.beam` oracle, not a mock
//!
//! The tracee is the committed `trace_o2_events.beam` fixture, compiled from
//! `crates/dreamvm-test-fixtures/sources/trace_o2_events.erl` against the
//! `mise.toml`-pinned OTP 29.0.5 (`cargo xtask gen-fixtures` +
//! `check-fixture-provenance`). The interpreter runs the real bytecode; the
//! real `register` / `link` / `unlink` / `unregister` BIFs fire the real procs
//! trace hooks; the real scheduler slot boundary fires the real `running`
//! events; and we assert on the actual trace tuples delivered to a tracer
//! process's mailbox.
//!
//! ## Expected sequences (probed against OTP 29.0.5)
//!
//! For `[procs]` on the tracee running `trace_o2_events:run(Other)`:
//!
//!   {trace, W, register,   o2_worker}
//!   {trace, W, link,       Other}
//!   {trace, W, unlink,     Other}
//!   {trace, W, unregister, o2_worker}
//!   {trace, W, exit,       normal}
//!
//! Under `[procs, timestamp]` every tuple becomes the 5-tuple `{trace_ts, W,
//! Tag, Data, {MS, S, US}}`. The oracle pins the timestamp by ARITY (5 vs 4)
//! and MONOTONIC ORDERING -- never the clock value -- per the design's section-7
//! oracle strategy (timestamps are normalised, not asserted absolutely). Pids
//! are pinned structurally (asserted as "a pid", not an exact number).
//!
//! OTP source:
//!   - erts/emulator/beam/register.c            (register/unregister events)
//!   - erts/emulator/beam/erl_proc_sig_queue.c  (link/unlink events)
//!   - erts/emulator/beam/erl_trace.c           (trace_proc / trace_sched)
//!   - erts/emulator/nifs/common/erl_tracer_nif.c (trace_ts timestamp append)

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_etf::owned_to_etf;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{OwnedTerm, Pid as DreamPid};
use dreamvm_trace::flags as trace_flags;
use erly_etf::Term;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// Build a scheduler with the `trace_o2_events` fixture loaded.
fn build_sched() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("trace_o2_events");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    (sched, module)
}

/// Spawn a process that parks immediately (waits forever), so its mailbox
/// accumulates messages without being consumed (used for both the tracer and
/// the `Other` link target).
fn spawn_parked(sched: &mut Scheduler) -> DreamPid {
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

/// Run `trace_o2_events:run(Other)` with the given trace flags, returning the
/// ordered trace messages delivered to the tracer.
fn run_scenario(extra_flags: u32) -> Vec<Term> {
    run_scenario_with_exit_retry(extra_flags, false)
}

fn run_scenario_with_exit_retry(extra_flags: u32, refuse_exit_preparation: bool) -> Vec<Term> {
    let (mut sched, module) = build_sched();

    // A parked tracer (never consumes its mailbox) + a parked `Other` for the
    // tracee to link to/unlink from (must be alive in the table).
    let tracer_pid = spawn_parked(&mut sched);
    let other_pid = spawn_parked(&mut sched);

    let run_fn = sched.atom_table().intern("run").expect("intern");
    let other_term = owned_pid(&mut sched, other_pid.clone());
    let tracee_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![other_term],
        },
        SpawnOpts::default(),
    );

    // Set TRACE_PROCS (+ any extra flags: timestamp / running) + tracer on the
    // tracee before its first slot.
    let flags = trace_flags::TRACE_PROCS | extra_flags;
    sched
        .test_with_resident_mut_preserving_membership(&tracee_pid, |proc| {
            proc.flags.trace_flags |= flags;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("tracee exists");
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
                tracee_pid.clone(),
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

    #[cfg(feature = "fault-inject")]
    if refuse_exit_preparation {
        sched.test_force_next_selected_owner_exit_monitor_tag_reservation_failure();
    }
    #[cfg(not(feature = "fault-inject"))]
    assert!(
        !refuse_exit_preparation,
        "exit retry proof requires fault-inject"
    );

    // Refuse initial preparation, then one admitted cleanup slice. The second
    // refusal proves a real in_exiting/out_exiting pair before final close.
    #[cfg(feature = "fault-inject")]
    let mut rearmed_exit_refusal = false;
    // A temporarily empty run queue is not completion: selected cleanup can
    // still own a timer-backed retry and the original tracee terminal.
    let mut tracee_exited = false;
    // Drive until the tracee exits.
    for _ in 0..50_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == tracee_pid => {
                tracee_exited = true;
                break;
            }
            RunResult::Exception(pid, err) if pid == tracee_pid => {
                panic!("tracee raised: {err:?}");
            }
            _ => {}
        }
        #[cfg(feature = "fault-inject")]
        if refuse_exit_preparation
            && !rearmed_exit_refusal
            && !sched.test_selected_owner_exit_monitor_tag_reservation_failure_pending()
        {
            sched.test_force_next_selected_owner_exit_monitor_tag_reservation_failure();
            rearmed_exit_refusal = true;
        }
    }

    assert!(
        tracee_exited,
        "the real tracee must finish its retained cleanup within the original drive bound"
    );
    #[cfg(feature = "fault-inject")]
    if refuse_exit_preparation {
        assert!(
            rearmed_exit_refusal,
            "the initial close refusal must precede cleanup retry"
        );
        assert!(
            !sched.test_selected_owner_exit_monitor_tag_reservation_failure_pending(),
            "the real tracee must reach the selected owner-exit reservation"
        );
    }
    take_messages(&mut sched, &tracer_pid)
}

// ---------------------------------------------------------------------------
// Assertion helpers -- pids pinned structurally, timestamps by arity + order
// ---------------------------------------------------------------------------

fn assert_is_pid(t: &Term) {
    assert!(matches!(&t, Term::Pid(_)), "expected a pid, got {t:?}");
}

fn assert_atom(t: &Term, expected: &str) {
    match &t {
        Term::Atom(a) => assert_eq!(a.as_str(), expected, "atom mismatch"),
        other => panic!("expected atom {expected}, got {other:?}"),
    }
}

/// Filter a tracer mailbox down to the procs-event tuples (drop scheduler
/// in/out events, which interleave non-deterministically with the procs
/// sequence depending on how many slots the tracee takes). Procs events are
/// the ones whose tag atom is one of the procs sub-events or `exit`.
fn procs_events(msgs: &[Term]) -> Vec<Term> {
    msgs.iter()
        .filter(|t| {
            let Term::Tuple(elems) = &t else {
                return false;
            };
            // Tag is at index 2 for both `trace` (4-tuple) and `trace_ts`
            // (5-tuple) shapes.
            let Some(tag) = elems.get(2) else {
                return false;
            };
            matches!(
                &tag,
                Term::Atom(a) if matches!(
                    a.as_str(),
                    "register" | "unregister" | "link" | "unlink" | "exit"
                )
            )
        })
        .cloned()
        .collect()
}

/// Assert a procs event `{trace[_ts], Pid, Tag, Data[, TS]}`. When `with_ts`,
/// the tuple is the 5-tuple `trace_ts` form and the head atom is `trace_ts`;
/// otherwise the 4-tuple `trace` form. Returns the timestamp element (5th) when
/// present so the caller can check monotonic ordering.
fn assert_proc_event<'a>(t: &'a Term, expected_tag: &str, with_ts: bool) -> Option<&'a Term> {
    let Term::Tuple(elems) = &t else {
        panic!("expected trace tuple, got {t:?}");
    };
    let want_len = if with_ts { 5 } else { 4 };
    assert_eq!(elems.len(), want_len, "proc event arity: {t:?}");
    assert_atom(&elems[0], if with_ts { "trace_ts" } else { "trace" });
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], expected_tag);
    // elems[3] is the Data (name atom or other pid); shape-checked by tag below.
    if with_ts { elems.get(4) } else { None }
}

// ---------------------------------------------------------------------------
// Scenario 1: procs sub-events (no timestamp) -- the core completeness check
// ---------------------------------------------------------------------------

#[test]
fn procs_subevents_match_otp() {
    let msgs = run_scenario(0);
    let events = procs_events(&msgs);
    assert_eq!(
        events.len(),
        5,
        "expected 5 procs events (register/link/unlink/unregister/exit), got: {events:?}"
    );

    // register: Data = the name atom `o2_worker`.
    assert_proc_event(&events[0], "register", false);
    if let Term::Tuple(e) = &events[0] {
        assert_atom(&e[3], "o2_worker");
    }

    // link: Data = the Other pid.
    assert_proc_event(&events[1], "link", false);
    if let Term::Tuple(e) = &events[1] {
        assert_is_pid(&e[3]);
    }

    // unlink: Data = the Other pid.
    assert_proc_event(&events[2], "unlink", false);
    if let Term::Tuple(e) = &events[2] {
        assert_is_pid(&e[3]);
    }

    // unregister: Data = the name atom `o2_worker`.
    assert_proc_event(&events[3], "unregister", false);
    if let Term::Tuple(e) = &events[3] {
        assert_atom(&e[3], "o2_worker");
    }

    // exit: Data = the reason atom `normal`.
    assert_proc_event(&events[4], "exit", false);
    if let Term::Tuple(e) = &events[4] {
        assert_atom(&e[3], "normal");
    }
}

// ---------------------------------------------------------------------------
// Scenario 2: procs + timestamp -- the {trace_ts, ...} 5-tuple shape
// ---------------------------------------------------------------------------

/// Read a `{MS, S, US}` now-timestamp 3-tuple as a total microsecond count for
/// monotonic-ordering comparison (the oracle asserts ordering, not values).
fn now_ts_micros(t: &Term) -> i128 {
    let Term::Tuple(e) = &t else {
        panic!("expected timestamp 3-tuple, got {t:?}");
    };
    assert_eq!(e.len(), 3, "now-timestamp must be a 3-tuple: {t:?}");
    let g = |x: &Term| i128::from(integer(x));
    g(&e[0]) * 1_000_000_000_000 + g(&e[1]) * 1_000_000 + g(&e[2])
}

#[test]
fn procs_timestamp_is_trace_ts_5tuple_monotonic() {
    let msgs = run_scenario(trace_flags::TRACE_TS_NOW);
    let events = procs_events(&msgs);
    assert_eq!(
        events.len(),
        5,
        "expected 5 timestamped procs events: {events:?}"
    );

    let mut last: Option<i128> = None;
    let tags = ["register", "link", "unlink", "unregister", "exit"];
    for (event, tag) in events.iter().zip(tags) {
        let ts = assert_proc_event(event, tag, /* with_ts */ true)
            .expect("timestamped event must carry a 5th element");
        let micros = now_ts_micros(ts);
        if let Some(prev) = last {
            assert!(
                micros >= prev,
                "timestamps must be monotonically non-decreasing: {prev} then {micros}"
            );
        }
        last = Some(micros);
    }
}

#[test]
fn monotonic_timestamp_is_bare_integer() {
    let msgs = run_scenario(trace_flags::TRACE_TS_MONOTONIC);
    let events = procs_events(&msgs);
    assert_eq!(events.len(), 5, "expected 5 events: {events:?}");

    // monotonic_timestamp: the 5th element is a BARE integer (not a tuple).
    let mut last: Option<i64> = None;
    for event in &events {
        let Term::Tuple(e) = &event else {
            panic!("expected trace_ts tuple");
        };
        assert_eq!(
            e.len(),
            5,
            "monotonic ts must be the 5-tuple form: {event:?}"
        );
        assert_atom(&e[0], "trace_ts");
        let n = integer(&e[4]);
        if let Some(prev) = last {
            assert!(
                n >= prev,
                "monotonic ts must be non-decreasing: {prev} then {n}"
            );
        }
        last = Some(n);
    }
}

#[test]
fn strict_monotonic_timestamp_is_time_unique_pair() {
    let msgs = run_scenario(trace_flags::TRACE_TS_STRICT_MONOTONIC);
    let events = procs_events(&msgs);
    assert_eq!(events.len(), 5, "expected 5 events: {events:?}");

    // strict_monotonic_timestamp: the 5th element is a {MonotonicTime, Unique}
    // 2-tuple. The unique component is strictly increasing across events.
    let mut last_unique: Option<i64> = None;
    for event in &events {
        let Term::Tuple(e) = &event else {
            panic!("expected trace_ts tuple");
        };
        assert_eq!(
            e.len(),
            5,
            "strict-mono ts must be the 5-tuple form: {event:?}"
        );
        let Term::Tuple(pair) = &e[4] else {
            panic!(
                "strict_monotonic_timestamp must be a 2-tuple, got {:?}",
                e[4]
            );
        };
        assert_eq!(
            pair.len(),
            2,
            "strict-mono ts pair must be {{Time, Unique}}"
        );
        assert!(
            matches!(
                &pair[0],
                Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_)
            ),
            "time must be an integer"
        );
        let unique = integer(&pair[1]);
        if let Some(prev) = last_unique {
            assert!(
                unique > prev,
                "strict-mono unique must be STRICTLY increasing: {prev} then {unique}"
            );
        }
        last_unique = Some(unique);
    }
}

// ---------------------------------------------------------------------------
// Scenario 3: scheduler `running` in/out events
// ---------------------------------------------------------------------------

#[test]
fn running_emits_in_out_scheduler_events() {
    let msgs = run_scenario(trace_flags::TRACE_SCHED);

    // Collect the scheduler in/out events. Shape: {trace, Pid, in|out, MFA}.
    let sched_events: Vec<&Term> = msgs
        .iter()
        .filter(|t| {
            let Term::Tuple(elems) = &t else {
                return false;
            };
            matches!(
                elems.get(2),
                Some(Term::Atom(a)) if matches!(a.as_str(), "in" | "out")
            )
        })
        .collect();

    // The tracee runs at least one slot, so there is at least one `in` and one
    // `out`. (Single-tracee, but the workload may span >1 slot; assert presence
    // + the MFA shape, per the design's "scheduler events as sets" strategy.)
    assert!(
        !sched_events.is_empty(),
        "expected at least one scheduler in/out event, got: {msgs:?}"
    );

    let mut saw_in = false;
    let mut saw_out = false;
    for ev in &sched_events {
        let Term::Tuple(elems) = &ev else {
            unreachable!()
        };
        assert_atom(&elems[0], "trace");
        assert_is_pid(&elems[1]);
        let Term::Atom(tag) = &elems[2] else {
            unreachable!()
        };
        match tag.as_str() {
            "in" => saw_in = true,
            "out" => saw_out = true,
            _ => unreachable!(),
        }
        // MFA is either {M, F, Arity} or the bare integer 0 (OTP's
        // `make_small(0)` fallback when the current function is unknown).
        match &elems[3] {
            Term::Tuple(mfa) => {
                assert_eq!(mfa.len(), 3, "MFA must be a 3-tuple: {ev:?}");
                assert!(
                    matches!(&mfa[0], Term::Atom(_)),
                    "MFA module must be an atom"
                );
                assert!(
                    matches!(&mfa[1], Term::Atom(_)),
                    "MFA function must be an atom"
                );
                assert!(
                    matches!(
                        &mfa[2],
                        Term::SmallInteger(_) | Term::Integer(_) | Term::BigInt(_)
                    ),
                    "MFA arity must be an int"
                );
            }
            Term::SmallInteger(0) | Term::Integer(0) => {}
            other => panic!("scheduler MFA must be {{M,F,A}} or 0, got {other:?}"),
        }
    }
    assert!(saw_in, "expected at least one `in` event: {sched_events:?}");
    assert!(
        saw_out,
        "expected at least one `out` event: {sched_events:?}"
    );

    // OTP erl_process.c traces termination slices as in_exiting/out_exiting,
    // then emits out_exited before deleting trace references. No exiting
    // continuation has an executing MFA (erl_trace.c::trace_sched_session).
    // Reuse the same real workload and the existing reservation refusal to
    // make an actual selected owner-exit service slice observable.
    let exiting = run_scenario_with_exit_retry(
        trace_flags::TRACE_SCHED_EXIT,
        cfg!(feature = "fault-inject"),
    );
    assert_eq!(procs_events(&exiting).len(), 5);
    let mut entered = false;
    let mut saw_exiting_pair = false;
    let mut final_edges = 0;
    let mut saw_exit = false;
    for message in &exiting {
        let Term::Tuple(fields) = message else {
            panic!("expected trace tuple: {message:?}");
        };
        let Some(Term::Atom(tag)) = fields.get(2) else {
            panic!("expected trace event atom: {message:?}");
        };
        match tag.as_str() {
            "exit" => saw_exit = true,
            "in_exiting" | "out_exiting" | "out_exited" => {
                assert_eq!(fields.len(), 4, "exiting event arity: {message:?}");
                assert_atom(&fields[0], "trace");
                assert_is_pid(&fields[1]);
                assert!(
                    matches!(fields[3], Term::SmallInteger(0) | Term::Integer(0)),
                    "exiting continuation MFA must be 0: {message:?}"
                );
                assert_eq!(final_edges, 0, "no exiting slice follows physical close");
                match tag.as_str() {
                    "in_exiting" => {
                        assert!(!entered, "each exiting slice has one entry");
                        entered = true;
                    }
                    "out_exiting" => {
                        // The first executing slot may enter termination
                        // after ordinary schedule-in, so OTP permits an
                        // initial out_exiting without an in_exiting.
                        saw_exiting_pair |= entered;
                        entered = false;
                    }
                    "out_exited" => {
                        assert!(saw_exit, "procs exit precedes final cleanup completion");
                        final_edges += 1;
                    }
                    _ => unreachable!(),
                }
            }
            _ => {}
        }
    }
    assert_eq!(
        final_edges, 1,
        "physical close emits one final edge: {exiting:?}"
    );
    if cfg!(feature = "fault-inject") {
        assert!(
            saw_exiting_pair,
            "the refused real close must park an exiting slice: {exiting:?}"
        );
    }
}

fn integer(value: &Term) -> i64 {
    match value {
        Term::SmallInteger(value) => i64::from(*value),
        Term::Integer(value) => i64::from(*value),
        Term::BigInt(value) => {
            let magnitude = value
                .digits
                .iter()
                .rev()
                .try_fold(0_i128, |n, byte| {
                    n.checked_mul(256)?.checked_add(i128::from(*byte))
                })
                .expect("timestamp magnitude fits i128");
            let signed = if value.sign == erly_etf::Sign::Negative {
                -magnitude
            } else {
                magnitude
            };
            i64::try_from(signed).expect("timestamp fits i64")
        }
        other => panic!("expected integer, got {other:?}"),
    }
}
fn take_messages(scheduler: &mut Scheduler, tracer: &DreamPid) -> Vec<Term> {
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
fn owned_pid(scheduler: &mut Scheduler, identity: DreamPid) -> OwnedTerm {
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
