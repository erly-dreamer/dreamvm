//! End-to-end OTP 27+ SESSION-SCOPED trace oracle (observability O5, session API).
//!
//! The companion to `dbg_trace_smoke_oracle.rs`. That oracle drives the LEGACY
//! session-less `erlang:trace/3` + `erlang:trace_pattern/3` path. This one drives
//! the OTP 27+ SESSION-SCOPED surface that the public `trace:*` module wraps,
//! by calling the `erts_internal:*` BIFs the module forwards to (the exact wire
//! contract): `trace_session_create/3`, `trace/4`, `trace_pattern/4`,
//! `trace_info/3`, `trace_session_destroy/1`.
//!
//! The fixture (`trace_session_smoke.erl`):
//!   1. spawns a dedicated tracer process,
//!   2. `erts_internal:trace_session_create(smoke_session, Tracer, [])` -- creates
//!      a session BOUND to that tracer,
//!   3. `erts_internal:trace_pattern(S, {M,compute,1}, true, [local])` -- a
//!      session-scoped call pattern (the `trace:function/4` half),
//!   4. `erts_internal:trace(S, Worker, true, [call, send, 'receive'])` -- a
//!      session-scoped flag set with NO `{tracer,_}`; delivery must route to the
//!      session tracer (the `trace:process/4` half),
//!   5. runs a deterministic traced workload, collects the tracer mailbox, and
//!   6. `erts_internal:trace_session_destroy(S)` -- tears the session down.
//!
//! `run/0` returns `{Traced, Flags, Destroyed, Msgs}`. The expected values,
//! captured live from OTP 29.0.5 driving the SAME `erts_internal:*` surface on
//! the SAME fixture, are:
//!   - `Traced    = {traced, local}`
//!   - `Flags     = {flags, [call, 'receive', send]}`
//!   - `Destroyed = true`
//!   - `Msgs`     = the 3-event session-tracer sequence below.
//!
//! Expected tracer mailbox (OTP 29.0.5, arrival order):
//!   | # | message                                                          |
//!   | - | ---------------------------------------------------------------- |
//!   | 0 | `{trace, W, 'receive', {do, 3, Owner}}`                          |
//!   | 1 | `{trace, W, call, {trace_session_smoke, compute, [3]}}`          |
//!   | 2 | `{trace, W, send, {result, [1,2,3]}, Owner}`                     |
//!
//! This is the strongest end-to-end coverage of DREAM's OTP 27+ session-trace
//! surface: it proves that a session created bound to a tracer, with a
//! session-scoped pattern + flags installed via the session-scoped BIFs,
//! delivers `call` / `send` / `receive` events to the SESSION's tracer -- the
//! path `:dbg` / `:recon` / `:redbug` rely on under OTP 27+. The Rust-level
//! `crate::trace::tests` already pin multi-session independence; this oracle
//! pins the BEAM-bytecode-driven single-session delivery against C BEAM.
//!
//! OTP source: `lib/kernel/src/trace.erl` (session_create/process/function/info),
//! `erts/emulator/beam/erl_bif_trace.c` (erts_internal_trace_4, trace_info_3),
//! `erts/emulator/beam/erl_trace.c` (per-session erts_call_trace / send / recv).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;

// ---------------------------------------------------------------------------
// Harness (same shape as dbg_trace_smoke_oracle.rs)
// ---------------------------------------------------------------------------

fn exception_failure(pid: dreamvm_term::Pid, error: dreamvm_interp::InterpError) -> ! {
    if let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = error {
        let (class, flags, reason, stacktrace) = exception.into_parts();
        panic!(
            "trace-session process {pid:?} raised class={class:?} flags={flags:?} reason={:?} stacktrace={:?}",
            dreamvm_etf::owned_to_etf(reason).expect("project actual exception reason"),
            dreamvm_etf::owned_to_etf(stacktrace).expect("project actual exception stacktrace"),
        );
    }
    panic!("trace-session process {pid:?} faulted: {error:?}");
}

/// Load `trace_session_smoke.beam`, run `run/0`, and return its `{Traced, Flags,
/// Destroyed, Msgs}` 4-tuple.
fn run_session_smoke() -> Term {
    run_entry("run")
}

/// Load `trace_session_smoke.beam` and run a 0-arity exported entry, returning
/// its value.
fn run_entry(entry_fn: &str) -> Term {
    run_entry_with_retry_observation(entry_fn, false).0
}

#[cfg(feature = "test-observability")]
fn run_entry_with_once_terminal_refusal(entry_fn: &str) -> (Term, bool) {
    run_entry_with_retry_observation(entry_fn, true)
}

fn run_entry_with_retry_observation(
    entry_fn: &str,
    force_once_terminal_refusal: bool,
) -> (Term, bool) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("trace_session_smoke");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    // Real spawn, demonitor-flush, and list calls need their pinned wrappers.
    for name in ["otp/erlang", "otp/erts_internal", "otp/lists"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse actual trace-session dependency");
        let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower actual trace-session dependency");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate exact trace-session dependency");
    }
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");

    #[cfg(feature = "test-observability")]
    if force_once_terminal_refusal {
        sched.test_force_selected_once_terminal_settlement_retry_after(0);
    }
    #[cfg(not(feature = "test-observability"))]
    let _ = force_once_terminal_refusal;

    let run_fn = sched.atom_table().intern(entry_fn).expect("intern entry");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut result: Option<Term> = None;
    #[cfg(feature = "test-observability")]
    let mut saw_once_terminal = false;
    #[cfg(not(feature = "test-observability"))]
    let saw_once_terminal = false;
    for _ in 0..1_000_000 {
        let run_result = sched.run_one();
        #[cfg(feature = "test-observability")]
        if sched
            .test_selected_once_terminal_observation(&entry)
            .is_some()
        {
            saw_once_terminal = true;
        }
        match run_result {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                result =
                    Some(dreamvm_etf::owned_to_etf(value).expect("portable trace-session result"));
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("trace_session_smoke entry exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                exception_failure(pid, err);
            }
            RunResult::Exception(pid, err) => {
                exception_failure(pid, err);
            }
            RunResult::NodeTerminated(reason) => {
                panic!(
                    "trace-session node terminated: {:?}",
                    dreamvm_etf::owned_to_etf(reason)
                );
            }
            RunResult::HaltRequested(status) => {
                panic!("trace-session node requested halt: {status}")
            }
            // Selected service completion can follow an empty runnable queue.
            // Continue within the original slot budget until the entry returns.
            RunResult::Drained => {}
            _ => {}
        }
    }

    (
        result.expect("trace_session_smoke entry never returned"),
        saw_once_terminal,
    )
}

/// Materialise a proper Erlang list term into a `Vec<Term>`.
fn term_list_to_vec(t: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = t;
    loop {
        match cur {
            Term::Nil => break,
            Term::List { elements, tail } => {
                out.extend(elements.iter().cloned());
                cur = tail;
            }
            other => panic!("expected a proper list, got {other:?}"),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Assertion helpers -- pids pinned structurally (design section 7)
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

fn tuple_elems(t: &Term) -> Vec<Term> {
    let Term::Tuple(elems) = t else {
        panic!("expected a tuple, got {t:?}");
    };
    elems.to_vec()
}

/// Assert a `[1,2,3]` integer list (the `compute(3)` result / call arg).
fn assert_int_list_123(t: &Term) {
    let elems = term_list_to_vec(t);
    let got: Vec<i64> = elems
        .iter()
        .map(|e| match e {
            Term::SmallInteger(n) => i64::from(*n),
            Term::Integer(n) => i64::from(*n),
            other => panic!("expected int in list, got {other:?}"),
        })
        .collect();
    assert_eq!(got, vec![1, 2, 3], "expected [1,2,3]");
}

/// Assert `{trace, W, 'receive', {do, 3, Owner}}`.
fn assert_receive_event(t: &Term) {
    let elems = tuple_elems(t);
    assert_eq!(elems.len(), 4, "receive event must be a 4-tuple: {t:?}");
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "receive");
    let payload = tuple_elems(&elems[3]);
    assert_eq!(payload.len(), 3, "{{do, N, From}} payload arity");
    assert_atom(&payload[0], "do");
    assert!(
        matches!(payload[1], Term::SmallInteger(3) | Term::Integer(3)),
        "N must be 3, got {:?}",
        payload[1]
    );
    assert_is_pid(&payload[2]);
}

/// Assert `{trace, W, call, {trace_session_smoke, compute, [3]}}`.
fn assert_call_event(t: &Term) {
    let elems = tuple_elems(t);
    assert_eq!(elems.len(), 4, "call event must be a 4-tuple: {t:?}");
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "call");
    let mfa = tuple_elems(&elems[3]);
    assert_eq!(mfa.len(), 3, "MFA arity");
    assert_atom(&mfa[0], "trace_session_smoke");
    assert_atom(&mfa[1], "compute");
    let args = term_list_to_vec(&mfa[2]);
    assert_eq!(args.len(), 1, "compute/1 takes one arg");
    assert!(
        matches!(args[0], Term::SmallInteger(3) | Term::Integer(3)),
        "call arg must be 3, got {:?}",
        args[0]
    );
}

/// Assert `{trace, W, send, {result, [1,2,3]}, Owner}`.
fn assert_send_event(t: &Term) {
    let elems = tuple_elems(t);
    assert_eq!(elems.len(), 5, "send event must be a 5-tuple: {t:?}");
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "send");
    let payload = tuple_elems(&elems[3]);
    assert_eq!(payload.len(), 2, "{{result, R}} payload arity");
    assert_atom(&payload[0], "result");
    assert_int_list_123(&payload[1]);
    assert_is_pid(&elems[4]); // recipient (Owner)
}

// ---------------------------------------------------------------------------
// The oracle
// ---------------------------------------------------------------------------

/// The full OTP 27+ session-scoped flow, driven end-to-end through the
/// `erts_internal:trace_session_create/3` + `trace/4` + `trace_pattern/4` +
/// `trace_info/3` + `trace_session_destroy/1` BIFs from BEAM bytecode, must:
///   - read back `{traced, local}` / `{flags, [call,'receive',send]}`,
///   - deliver the exact 3-event `receive` / `call` / `send` sequence OTP
///     29.0.5 delivers to the SESSION's tracer, and
///   - return `true` from session_destroy.
#[test]
fn trace_session_smoke_matches_otp_29() {
    let result = run_session_smoke();
    let top = tuple_elems(&result);
    assert_eq!(
        top.len(),
        4,
        "run/0 must return {{Traced, Flags, Destroyed, Msgs}}; got {result:?}"
    );

    // Traced = {traced, local}
    let traced = tuple_elems(&top[0]);
    assert_eq!(traced.len(), 2, "trace_info traced read-back arity");
    assert_atom(&traced[0], "traced");
    assert_atom(&traced[1], "local");

    // Flags = {flags, [call, 'receive', send]}
    let flags = tuple_elems(&top[1]);
    assert_eq!(flags.len(), 2, "trace_info flags read-back arity");
    assert_atom(&flags[0], "flags");
    let flag_atoms: Vec<String> = term_list_to_vec(&flags[1])
        .iter()
        .map(|t| match t {
            Term::Atom(a) => a.as_str().to_string(),
            other => panic!("expected flag atom, got {other:?}"),
        })
        .collect();
    let mut sorted = flag_atoms.clone();
    sorted.sort();
    assert_eq!(
        sorted,
        vec![
            "call".to_string(),
            "receive".to_string(),
            "send".to_string()
        ],
        "session flags read-back (order-insensitive): {flag_atoms:?}"
    );

    // Destroyed = true
    assert_atom(&top[2], "true");

    // Msgs = [receive, call, send] to the session tracer.
    let msgs = term_list_to_vec(&top[3]);
    assert_eq!(
        msgs.len(),
        3,
        "expected receive + call + send to the session tracer (OTP 29.0.5); got {msgs:?}"
    );
    assert_receive_event(&msgs[0]);
    assert_call_event(&msgs[1]);
    assert_send_event(&msgs[2]);
}

/// A refused destination after session retirement must replay the original
/// boolean result from the resident once terminal, without invoking destroy
/// again and observing the now-destroyed session as `false`.
#[cfg(feature = "test-observability")]
#[test]
fn trace_session_destroy_true_survives_destination_refusal() {
    let (result, saw_once_terminal) = run_entry_with_once_terminal_refusal("run");
    assert!(
        saw_once_terminal,
        "destroy result was not retained for retry"
    );
    let top = tuple_elems(&result);
    assert_eq!(top.len(), 4);
    assert_atom(&top[2], "true");
}

/// A refused destination after `trace_session_destroy/1` rejects a malformed
/// handle must replay the original `badarg`, rather than executing the BIF
/// again on the retry.
#[cfg(feature = "test-observability")]
#[test]
fn trace_session_destroy_badarg_survives_destination_refusal() {
    let (result, saw_once_terminal) = run_entry_with_once_terminal_refusal("session_handle_errors");
    assert!(
        saw_once_terminal,
        "destroy error was not retained for retry"
    );
    let outcomes = term_list_to_vec(&result);
    assert_eq!(outcomes.len(), 14, "fixture result shape: {result:?}");
    for (index, outcome) in outcomes[..13].iter().enumerate() {
        assert!(
            matches!(outcome, Term::Atom(a) if a.as_str() == "badarg"),
            "refused trace-session destroy error changed at {index}: {outcome:?}"
        );
    }
    assert_atom(&outcomes[13], "false");
}

/// Assert a `{Name, Index}` session identity tuple.
fn assert_session_pair(t: &Term, name: &str, index: i64) {
    let elems = tuple_elems(t);
    assert_eq!(
        elems.len(),
        2,
        "session pair must be {{Name, Index}}: {t:?}"
    );
    assert_atom(&elems[0], name);
    assert!(
        matches!(&elems[1], Term::SmallInteger(n) if i64::from(*n) == index)
            || matches!(&elems[1], Term::Integer(n) if i64::from(*n) == index),
        "session index for {name} must be {index}, got {:?}",
        elems[1]
    );
}

/// `trace:session_info/1` (-> `erts_internal:trace_info(any, _, session)`) must
/// enumerate the sessions matching the target as `{Name, Index}`, matching OTP
/// 29.0.5. This pins the session-name read-back (the name is preserved from
/// `session_create`) and the three target forms:
///   - by-pid:  `[{sess_a, 0}]`            (sessions tracing the worker)
///   - by-MFA:  `[{sess_a, 0}]`            (sessions with that call pattern)
///   - all:     `[{sess_a,0},{sess_b,1},{legacy,default}]`
///   - untraced target: `[]`.
#[test]
fn trace_session_info_matches_otp_29() {
    let result = run_entry("session_info_probe");
    let top = tuple_elems(&result);
    assert_eq!(
        top.len(),
        4,
        "session_info_probe/0 must return {{ByPid, ByMfa, All, Untraced}}; got {result:?}"
    );

    // ByPid = [{sess_a, 0}]
    let by_pid = term_list_to_vec(&top[0]);
    assert_eq!(by_pid.len(), 1, "exactly one session traces the worker");
    assert_session_pair(&by_pid[0], "sess_a", 0);

    // ByMfa = [{sess_a, 0}]
    let by_mfa = term_list_to_vec(&top[1]);
    assert_eq!(by_mfa.len(), 1, "exactly one session patterns compute/1");
    assert_session_pair(&by_mfa[0], "sess_a", 0);

    // All = [{sess_a, 0}, {sess_b, 1}, {legacy, default}]
    let all = term_list_to_vec(&top[2]);
    assert_eq!(
        all.len(),
        3,
        "two custom sessions + the legacy default; got {all:?}"
    );
    assert_session_pair(&all[0], "sess_a", 0);
    assert_session_pair(&all[1], "sess_b", 1);
    // The default session is the distinguished {legacy, default} entry.
    let legacy = tuple_elems(&all[2]);
    assert_eq!(legacy.len(), 2, "legacy entry arity");
    assert_atom(&legacy[0], "legacy");
    assert_atom(&legacy[1], "default");

    // Untraced = [] (a process no session traces).
    assert!(
        matches!(top[3], Term::Nil),
        "an untraced target must list no sessions; got {:?}",
        top[3]
    );
}

/// OTP rejects malformed and destroyed handles everywhere a live custom
/// session is required. `session_destroy/1` is the one exception: a valid
/// strong handle for an already-destroyed session returns `false`.
#[test]
fn trace_session_handle_validation_matches_otp_29() {
    let result = run_entry("session_handle_errors");
    let outcomes = term_list_to_vec(&result);
    assert_eq!(outcomes.len(), 14, "fixture result shape: {result:?}");

    for (index, outcome) in outcomes[..13].iter().enumerate() {
        assert!(
            matches!(outcome, Term::Atom(a) if a.as_str() == "badarg"),
            "session handle probe {index} diverged from OTP 29.0.5: {outcome:?}"
        );
    }
    assert_atom(&outcomes[13], "false");
}

/// Unknown entries, improper lists, non-list arguments, malformed entries,
/// DREAM's former non-OTP `reset` flag, and conflicting `global`/`local`
/// scopes all raise `badarg`. The contract is identical through the public
/// legacy wrapper, its internal substrate, and a live custom session. Event
/// patterns reject every non-empty option list as well.
#[test]
fn trace_pattern_option_validation_matches_otp_29() {
    let result = run_entry("trace_pattern_option_errors");
    let groups = tuple_elems(&result);
    assert_eq!(groups.len(), 4, "fixture result shape: {result:?}");

    for (name, group, expected_len) in [
        ("erts_internal legacy", &groups[0], 9),
        ("public legacy", &groups[1], 9),
        ("session scoped", &groups[2], 9),
        ("send event", &groups[3], 3),
    ] {
        let outcomes = term_list_to_vec(group);
        assert_eq!(outcomes.len(), expected_len, "{name} fixture result shape");
        for (index, outcome) in outcomes.iter().enumerate() {
            assert!(
                matches!(outcome, Term::Atom(a) if a.as_str() == "badarg"),
                "{name} option probe {index} diverged from OTP 29.0.5: {outcome:?}"
            );
        }
    }
}
