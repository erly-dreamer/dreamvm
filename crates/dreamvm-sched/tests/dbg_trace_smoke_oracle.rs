#![cfg(feature = "beam")]

//! End-to-end `:dbg` / `recon`-style trace oracle.
//!
//! This proves that match-spec evaluation, trace tuple completeness, and trace
//! match-spec actions compose into a working `:dbg` / `:recon` surface that is
//! driven through the real public BIFs from BEAM bytecode. The focused
//! `trace_matchspec_oracle.rs` suite installs registry state directly to test
//! the evaluator in isolation.
//!
//! ## End-to-end boundary
//!
//! `trace_matchspec_oracle.rs` installs a trace pattern and the
//! tracee's PCB flags directly from Rust, then asserts the engine's output. It
//! covers the evaluator. This oracle instead loads a single `.beam`
//! (`dbg_trace_smoke`) whose `run/0` plays the role `:dbg` / `recon`
//! play in production:
//!   1. spawns a dedicated tracer process (the `recon_trace` receiver model),
//!   2. installs a call-trace pattern carrying a match-spec with actions via
//!      `erlang:trace_pattern(MFA, MS, [local])` (the `dbg:tpl` half),
//!   3. enables `call` tracing on a worker with `{tracer, TracerPid}` via
//!      `erlang:trace(Worker, true, [call, {tracer, T}])` (the `dbg:p` half),
//!   4. runs a deterministic traced workload, and
//!   5. collects the trace messages the tracer received.
//!
//! Every step runs as real interpreter dispatch through the actual BIF surface
//! (`erlang:trace_pattern/3` + `erlang:trace/3`, which forward to the
//! `erts_internal:*` substrate). The oracle asserts the collected sequence the
//! fixture returns matches what the pinned OTP produces for the same fixture,
//! message-for-message, with pids pinned structurally.
//!
//! ## Session-tracer coverage
//!
//! The full `:dbg` smoke (`dreamvm/tests/dbg_tracer_probe.rs`
//! `dbg_tracer_tpl_and_traced_call`) covers session tracer selection.
//! `erts_internal:trace_session_create/3` must retain its `Tracer` argument.
//! When `dbg:p(all,[call])` calls
//! `trace:process(Session, all, true, [call])`, the flag list contains no
//! `{tracer, _}` entry. Ignoring the session tracer would route events to the
//! API caller, the `dbg` server itself, which reports "** dbg got garbage" for
//! otherwise well-formed trace messages. DREAM stores the session tracer at
//! create time and resolves it in `apply_trace_spec`. This oracle
//! exercises the same delivery path via the legacy `{tracer, Pid}` flag (the
//! `recon_trace` model), which the same change keeps green.
//!
//! ## Expected sequence (probed against OTP 29.0.5)
//!
//! `dbg_trace_smoke:run/0` returns the tracer's collected messages in order.
//! The match spec is `[{'_', [], [{return_trace}, {message, traced}]}]`:
//!
//! | # | message                                                        |
//! | - | -------------------------------------------------------------- |
//! | 0 | `{trace, W, call, {dbg_trace_smoke, step, [5]},  traced}`       |
//! | 1 | `{trace, W, return_from, {dbg_trace_smoke, step, 1}, positive}` |
//! | 2 | `{trace, W, call, {dbg_trace_smoke, step, [0]},  traced}`       |
//! | 3 | `{trace, W, return_from, {dbg_trace_smoke, step, 1}, zero}`     |
//! | 4 | `{trace, W, call, {dbg_trace_smoke, step, [-3]}, traced}`       |
//! | 5 | `{trace, W, return_from, {dbg_trace_smoke, step, 1}, negative}` |
//!
//! Captured live from the pinned OTP by running the committed fixture under
//! `escript`. DREAM must reproduce it.
//!
//! OTP source: `lib/runtime_tools/src/dbg.erl` (tpl/4 -> trace_pattern,
//! p/2 -> trace), `erts/emulator/beam/erl_db_util.c` (db_prog_match),
//! `erl_trace.c` (erts_call_trace / erts_trace_return).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

/// Load `dbg_trace_smoke.beam`, run `run/0`, and return the message list the
/// fixture's tracer collected (the `run/0` return value).
fn run_smoke() -> Vec<Term> {
    let bytes = dreamvm_test_fixtures::fixture_bytes("dbg_trace_smoke");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    // The tracer collector calls the real lists:reverse/1 wrapper.
    for name in ["otp/erlang", "otp/lists"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse actual trace wrapper");
        let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower actual trace wrapper");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate exact trace wrapper");
    }
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Drive the scheduler until the owner `run/0` process exits, returning its
    // value. The fixture spawns a tracer + a worker; `run_one` interleaves all
    // three until the monitor fires and the owner returns the collected list.
    let mut result: Option<Term> = None;
    for _ in 0..1_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                result =
                    Some(dreamvm_etf::owned_to_etf(value).expect("project selected trace result"));
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("dbg_trace_smoke:run/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("dbg_trace_smoke:run/0 raised: {err:?}");
            }
            RunResult::Exception(pid, error) => {
                panic!("trace peer {pid:?} raised: {error:?}");
            }
            RunResult::NodeTerminated(reason) => {
                panic!(
                    "trace node terminated: {:?}",
                    dreamvm_etf::owned_to_etf(reason)
                );
            }
            RunResult::HaltRequested(status) => panic!("trace node requested halt: {status}"),
            // An empty runnable queue can precede selected service completion.
            // Keep the original slot bound and wait for the entry's terminal.
            RunResult::Drained => {}
            _ => {}
        }
    }

    let value = result.expect("dbg_trace_smoke:run/0 never returned");
    term_list_to_vec(&value)
}

/// Materialise a proper Erlang list term into a `Vec<Term>` of its elements.
fn term_list_to_vec(t: &Term) -> Vec<Term> {
    match t {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.clone(),
        other => panic!("expected a proper list, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Assertion helpers -- pids pinned structurally
// ---------------------------------------------------------------------------

fn assert_atom(t: &Term, expected: &str) {
    match t {
        Term::Atom(a) => assert_eq!(a.as_str(), expected, "atom mismatch"),
        other => panic!("expected atom {expected}, got {other:?}"),
    }
}

fn assert_is_pid(t: &Term) {
    assert!(matches!(t, Term::Pid(_)), "expected a pid, got {t:?}");
}

/// Assert `{trace, W, call, {dbg_trace_smoke, step, [Arg]}, traced}` (5-tuple --
/// the `{message, traced}` action appends the 5th element).
fn assert_call(t: &Term, expected_arg: i64) {
    let Term::Tuple(elems) = t else {
        panic!("expected call trace tuple, got {t:?}");
    };
    assert_eq!(
        elems.len(),
        5,
        "call tuple must be a 5-tuple ({{message}}): {t:?}"
    );
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "call");
    let Term::Tuple(mfa) = &elems[3] else {
        panic!("expected MFA tuple, got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3);
    assert_atom(&mfa[0], "dbg_trace_smoke");
    assert_atom(&mfa[1], "step");
    let Term::List {
        elements: args,
        tail,
    } = &mfa[2]
    else {
        panic!("expected args list, got {:?}", mfa[2]);
    };
    assert_eq!(args.len(), 1, "step/1 takes a single arg");
    assert!(
        matches!(&args[0], Term::SmallInteger(n) if i64::from(*n) == expected_arg)
            || matches!(&args[0], Term::Integer(n) if i64::from(*n) == expected_arg),
        "call arg: {:?}",
        args[0]
    );
    assert!(
        matches!(tail.as_ref(), Term::Nil),
        "step/1 takes a proper args list"
    );
    assert_atom(&elems[4], "traced");
}

/// Assert `{trace, W, return_from, {dbg_trace_smoke, step, 1}, Tag}` (the
/// `{return_trace}` action's 5-tuple carrying the return value).
fn assert_return_from(t: &Term, expected_tag: &str) {
    let Term::Tuple(elems) = t else {
        panic!("expected return_from trace tuple, got {t:?}");
    };
    assert_eq!(elems.len(), 5, "return_from tuple arity: {t:?}");
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "return_from");
    let Term::Tuple(mfa) = &elems[3] else {
        panic!("expected MFA tuple, got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3);
    assert_atom(&mfa[0], "dbg_trace_smoke");
    assert_atom(&mfa[1], "step");
    assert!(
        matches!(&mfa[2], Term::SmallInteger(1) | Term::Integer(1)),
        "step arity must be 1"
    );
    assert_atom(&elems[4], expected_tag);
}

// ---------------------------------------------------------------------------
// The oracle
// ---------------------------------------------------------------------------

/// The full `:dbg` / `recon`-style flow, driven end-to-end through the public
/// `erlang:trace_pattern/3` + `erlang:trace/3` BIFs from BEAM bytecode, must
/// deliver to the dedicated tracer process the exact 6-message sequence OTP
/// 29.0.5 delivers for the same fixture.
#[test]
fn dbg_trace_smoke_matches_otp_29() {
    let msgs = run_smoke();
    assert_eq!(
        msgs.len(),
        6,
        "expected 3 call + 3 return_from interleaved (OTP 29.0.5); got {msgs:?}"
    );
    assert_call(&msgs[0], 5);
    assert_return_from(&msgs[1], "positive");
    assert_call(&msgs[2], 0);
    assert_return_from(&msgs[3], "zero");
    assert_call(&msgs[4], -3);
    assert_return_from(&msgs[5], "negative");
}
