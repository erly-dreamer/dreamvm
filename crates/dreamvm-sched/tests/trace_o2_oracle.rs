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
use dreamvm_ir::{DreamModule, PortableModuleAtomImage, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{Pid as DreamPid, ReprView, Term};
use dreamvm_trace::flags as trace_flags;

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
    let mut sched = Scheduler::new(atom_table, bif_table);
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");
    (sched, module)
}

/// Spawn a process that parks immediately (waits forever), so its mailbox
/// accumulates messages without being consumed (used for both the tracer and
/// the `Other` link target).
fn spawn_parked(sched: &mut Scheduler) -> DreamPid {
    use dreamvm_ir::{FunctionIr, Instruction, Label, LabelOffsets, Register};

    let module_atom: erly_symbols::Atom = "parked_proc".parse().expect("module atom");
    let function_atom: erly_symbols::Atom = "run".parse().expect("function atom");
    let atom_image = PortableModuleAtomImage::new(vec![module_atom.clone(), function_atom.clone()])
        .expect("portable atom image");
    let mod_name = atom_image.locus_of(&module_atom).expect("module locus");
    let func_locus = atom_image.locus_of(&function_atom).expect("function locus");
    let func_name = sched.atom_table().intern("run").expect("intern");

    let instructions = vec![
        Instruction::Label { n: 1 },
        Instruction::LoopRec {
            fail: Label(2),
            dst: Register::X(0),
        },
        Instruction::Label { n: 2 },
        Instruction::Wait { start: Label(1) },
    ];
    let mut label_offsets = LabelOffsets::new();
    for (i, instr) in instructions.iter().enumerate() {
        if let Instruction::Label { n } = instr {
            label_offsets.insert(Label(*n), i);
        }
    }
    let m = DreamModule::with_defaults(
        atom_image,
        mod_name,
        vec![FunctionIr {
            name: func_locus,
            arity: 0,
            entry: Label(1),
        }],
        instructions,
        label_offsets,
    );
    let m = sched
        .activate_portable_module(Arc::new(m))
        .expect("activate exact parked owner");
    sched.spawn_activated_module(
        m,
        EntryPoint {
            function: func_name,
            args: vec![],
        },
        SpawnOpts::default(),
    )
}

/// Run `trace_o2_events:run(Other)` with the given trace flags, returning the
/// ordered trace messages delivered to the tracer.
fn run_scenario(extra_flags: u32) -> Vec<Term> {
    let (mut sched, module) = build_sched();

    // A parked tracer (never consumes its mailbox) + a parked `Other` for the
    // tracee to link to/unlink from (must be alive in the table).
    let tracer_pid = spawn_parked(&mut sched);
    let other_pid = spawn_parked(&mut sched);

    let run_fn = sched.atom_table().intern("run").expect("intern");
    let other_term = Term::pid(other_pid.clone());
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

    // Drive until the tracee exits.
    for _ in 0..50_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == tracee_pid => break,
            RunResult::Exception(pid, err) if pid == tracee_pid => {
                panic!("tracee raised: {err:?}");
            }
            RunResult::Drained => break,
            _ => {}
        }
    }

    sched
        .test_with_resident(&tracer_pid, |process| process.inbox.peek_all())
        .expect("tracer exists")
}

// ---------------------------------------------------------------------------
// Assertion helpers -- pids pinned structurally, timestamps by arity + order
// ---------------------------------------------------------------------------

fn assert_is_pid(t: &Term) {
    assert!(
        matches!(t.view(), ReprView::Pid(_)),
        "expected a pid, got {t:?}"
    );
}

fn assert_atom(t: &Term, expected: &str) {
    match t.view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), expected, "atom mismatch"),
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
            let ReprView::Tuple(elems) = t.view() else {
                return false;
            };
            // Tag is at index 2 for both `trace` (4-tuple) and `trace_ts`
            // (5-tuple) shapes.
            let Some(tag) = elems.get(2) else {
                return false;
            };
            matches!(
                tag.view(),
                ReprView::Atom(a) if matches!(
                    a.atom().as_str(),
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
    let ReprView::Tuple(elems) = t.view() else {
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
    if let ReprView::Tuple(e) = events[0].view() {
        assert_atom(&e[3], "o2_worker");
    }

    // link: Data = the Other pid.
    assert_proc_event(&events[1], "link", false);
    if let ReprView::Tuple(e) = events[1].view() {
        assert_is_pid(&e[3]);
    }

    // unlink: Data = the Other pid.
    assert_proc_event(&events[2], "unlink", false);
    if let ReprView::Tuple(e) = events[2].view() {
        assert_is_pid(&e[3]);
    }

    // unregister: Data = the name atom `o2_worker`.
    assert_proc_event(&events[3], "unregister", false);
    if let ReprView::Tuple(e) = events[3].view() {
        assert_atom(&e[3], "o2_worker");
    }

    // exit: Data = the reason atom `normal`.
    assert_proc_event(&events[4], "exit", false);
    if let ReprView::Tuple(e) = events[4].view() {
        assert_atom(&e[3], "normal");
    }
}

// ---------------------------------------------------------------------------
// Scenario 2: procs + timestamp -- the {trace_ts, ...} 5-tuple shape
// ---------------------------------------------------------------------------

/// Read a `{MS, S, US}` now-timestamp 3-tuple as a total microsecond count for
/// monotonic-ordering comparison (the oracle asserts ordering, not values).
fn now_ts_micros(t: &Term) -> i128 {
    let ReprView::Tuple(e) = t.view() else {
        panic!("expected timestamp 3-tuple, got {t:?}");
    };
    assert_eq!(e.len(), 3, "now-timestamp must be a 3-tuple: {t:?}");
    let g = |x: &Term| match x.view() {
        ReprView::Int(n) => n as i128,
        other => panic!("timestamp component not an int: {other:?}"),
    };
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
        let ReprView::Tuple(e) = event.view() else {
            panic!("expected trace_ts tuple");
        };
        assert_eq!(
            e.len(),
            5,
            "monotonic ts must be the 5-tuple form: {event:?}"
        );
        assert_atom(&e[0], "trace_ts");
        let ReprView::Int(n) = e[4].view() else {
            panic!("monotonic_timestamp must be a bare integer, got {:?}", e[4]);
        };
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
        let ReprView::Tuple(e) = event.view() else {
            panic!("expected trace_ts tuple");
        };
        assert_eq!(
            e.len(),
            5,
            "strict-mono ts must be the 5-tuple form: {event:?}"
        );
        let ReprView::Tuple(pair) = e[4].view() else {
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
            matches!(pair[0].view(), ReprView::Int(_)),
            "time must be an integer"
        );
        let ReprView::Int(unique) = pair[1].view() else {
            panic!("unique must be an integer");
        };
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
            let ReprView::Tuple(elems) = t.view() else {
                return false;
            };
            matches!(
                elems.get(2).map(|x| x.view()),
                Some(ReprView::Atom(a)) if matches!(a.atom().as_str(), "in" | "out")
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
        let ReprView::Tuple(elems) = ev.view() else {
            unreachable!()
        };
        assert_atom(&elems[0], "trace");
        assert_is_pid(&elems[1]);
        let ReprView::Atom(tag) = elems[2].view() else {
            unreachable!()
        };
        match tag.atom().as_str() {
            "in" => saw_in = true,
            "out" => saw_out = true,
            _ => unreachable!(),
        }
        // MFA is either {M, F, Arity} or the bare integer 0 (OTP's
        // `make_small(0)` fallback when the current function is unknown).
        match elems[3].view() {
            ReprView::Tuple(mfa) => {
                assert_eq!(mfa.len(), 3, "MFA must be a 3-tuple: {ev:?}");
                assert!(
                    matches!(mfa[0].view(), ReprView::Atom(_)),
                    "MFA module must be an atom"
                );
                assert!(
                    matches!(mfa[1].view(), ReprView::Atom(_)),
                    "MFA function must be an atom"
                );
                assert!(
                    matches!(mfa[2].view(), ReprView::Int(_)),
                    "MFA arity must be an int"
                );
            }
            ReprView::Int(0) => {}
            other => panic!("scheduler MFA must be {{M,F,A}} or 0, got {other:?}"),
        }
    }
    assert!(saw_in, "expected at least one `in` event: {sched_events:?}");
    assert!(
        saw_out,
        "expected at least one `out` event: {sched_events:?}"
    );
}
