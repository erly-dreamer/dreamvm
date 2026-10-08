//! Differential oracle for trace match-spec evaluation.
//!
//! DREAM stores trace match-specs (`erlang:trace_pattern/3`) AND now evaluates
//! them at the traced call site, reusing the shared `dreamvm-ets` match-spec
//! engine (mirroring OTP's `db_prog_match`, shared between ETS `select` and
//! tracing). This oracle drives a REAL traced execution of the
//! `trace_matchspec.beam` fixture and asserts the exact sequence of trace
//! messages a tracer receives matches what OTP 29.0.5 produces for the same
//! match spec.
//!
//! ## Why this is a real-`.beam` oracle, not a mock
//!
//! The tracee is the committed `trace_matchspec.beam` fixture, compiled from
//! `crates/dreamvm-test-fixtures/sources/trace_matchspec.erl` against the
//! `mise.toml`-pinned OTP 29.0.5 (`cargo xtask gen-fixtures` +
//! `check-fixture-provenance`). The interpreter runs the real bytecode, the
//! real call-trace dispatch fires the real match-spec evaluator, and we assert
//! on the actual trace tuples delivered to a tracer process's mailbox. A test
//! that asserted on the evaluator's `TraceMatchResult` directly would be
//! testing the engine, not the VM -- the anti-pattern this oracle avoids.
//!
//! ## Expected sequences (probed against OTP 29.0.5)
//!
//! The workload (`trace_matchspec:run_classify/0`) calls `classify/1` three
//! times in a deterministic order: `classify(5)`, `classify(0)`,
//! `classify(-3)`, returning `positive` / `zero` / `negative`. A tracer
//! collects every `{trace, Pid, ...}` message in order. Pids are pinned
//! structurally (asserted as "a pid", not an exact number), per the design's
//! oracle strategy (section 7).
//!
//! | scenario        | match spec                              | OTP messages |
//! | --------------- | --------------------------------------- | ------------ |
//! | guard_gate      | `[{['$1'],[{'>','$1',0}],[]}]`           | 1: call [5]  |
//! | return_trace    | `[{'_',[],[{return_trace}]}]`            | 6: call+return_from x3 |
//! | message         | `[{'_',[],[{message,matched}]}]`         | 3: call,...,matched (5-tuple) |
//! | message_false   | `[{['$1'],[{'<','$1',0}],[{message,false}]}]` | 0 (false suppresses) |
//! | caller          | `[{'_',[],[{message,{caller}}]}]`        | 3: each appends `{trace_matchspec,run_classify,0}` |
//! | process_dump    | `[{'_',[],[{message,{process_dump}}]}]` | 3: each appends a backtrace binary |
//!
//! The `{caller}` and `{process_dump}` actions read the traced process's live
//! stack at the call site, not through a cross-process snapshot. `{caller}`
//! is the MFA of the frame making the call (probed against OTP 29.0.5:
//! `{trace_matchspec, run_classify, 0}`), `{process_dump}` is that process's
//! live backtrace binary, pinned by content like `process_info(P, backtrace)`.
//!
//! OTP source: `erts/emulator/beam/erl_db_util.c` (`db_prog_match`),
//! `erl_trace.c` (`erts_call_trace` / `erts_trace_return`),
//! `erts/emulator/nifs/common/erl_tracer_nif.c` (the trace tuple shape: a
//! `match_spec_result` term is appended when not `am_true`).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_code_server::ActivatedExecutionModule;
use dreamvm_etf::owned_to_etf;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::Pid;
use dreamvm_trace::registry::{MatchSpecValue, MfaKey};
use erly_etf::Term;

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Term {
    Term::Atom(erly_symbols::Atom::from_utf8(s.as_bytes()).expect("ascii atom"))
}

fn int(n: i64) -> Term {
    Term::Integer(i32::try_from(n).expect("fixture integer fits i32"))
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

fn list(items: Vec<Term>) -> Term {
    Term::List {
        elements: items,
        tail: Box::new(Term::Nil),
    }
}

/// Build a scheduler with the `trace_matchspec` fixture loaded; returns
/// `(sched, module)`.
fn build_sched() -> (Scheduler, Arc<ActivatedExecutionModule>) {
    let bytes = dreamvm_test_fixtures::fixture_bytes("trace_matchspec");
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

/// Install a `trace_pattern({trace_matchspec, classify, 1}, MatchSpec, [local])`
/// pattern in the scheduler's VM registry (the same registry the interpreter
/// reads during dispatch).
fn install_pattern(sched: &mut Scheduler, ms_term: Term) {
    let program = compile_pattern(sched, ms_term);
    let vm = sched.vm_registries();
    {
        let mut map = vm.trace.write().unwrap();
        let reg = map.get_or_default_mut(0 /* SESSION_DEFAULT */);
        let key = MfaKey {
            module: "trace_matchspec".to_string(),
            function: "classify".to_string(),
            arity: 1,
        };
        reg.local_patterns
            .insert(key, MatchSpecValue::MatchSpec(program));
    }
    // Bump the "sessions with patterns" fast-path counter ON THIS SCHEDULER'S
    // VM. We must write to `sched.vm_registries()` directly rather than via the
    // `session_pattern_count_delta` helper: that helper targets the
    // slot-scoped `CURRENT_VM`, which is unset here (we run off-slot), so it
    // would land on the process-wide fallback VM instead of the scheduler VM
    // the interpreter reads during dispatch. With patterns installed but the
    // counter on the wrong VM, `call_trace_active` takes its
    // `sessions_with_patterns == 0` fast-path and traces nothing.
    vm.sessions_with_patterns
        .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Run `trace_matchspec:run_classify/0` with TRACE_CALLS + the given pattern,
/// returning the ordered trace messages delivered to the tracer.
fn run_scenario(ms_term: Term) -> Vec<Term> {
    run_scenario_with_flags(ms_term, dreamvm_trace::flags::TRACE_CALLS)
}

fn run_scenario_with_flags(ms_term: Term, flags: u32) -> Vec<Term> {
    let (mut sched, module) = build_sched();

    // A tracer process that simply parks: spawn an entry that immediately
    // waits forever so it never consumes its mailbox. We then read its mailbox
    // directly after the run.
    let tracer_pid = spawn_parked(&mut sched);

    install_pattern(&mut sched, ms_term);

    let run_fn = sched.atom_table().intern("run_classify").expect("intern");
    let tracee_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    // Set the trace flags + tracer on the tracee before its first slot.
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
        publish_tracee(&mut map, &tracee_pid, &tracer_pid, flags);
    }

    let routes = dreamvm_bif_erlang::trace::snapshot_selected_call_routes(
        &sched.vm_registries(),
        &tracee_pid,
        "trace_matchspec",
        "classify",
        1,
    );
    assert_eq!(routes.len(), 1, "exact classify trace route is registered");
    // Drive until the tracee exits.
    let mut completed = false;
    for _ in 0..50_000 {
        match sched.run_one() {
            RunResult::Exited(pid, dreamvm_sched::SchedulerExitReason::Normal, value)
                if pid == tracee_pid =>
            {
                let result = owned_to_etf(value).expect("portable tracee result");
                assert_eq!(
                    result,
                    tuple(vec![atom("positive"), atom("zero"), atom("negative")]),
                    "trace workload completes"
                );
                completed = true;
                break;
            }
            RunResult::Exited(pid, reason, value) if pid == tracee_pid => {
                panic!("tracee exited {reason:?}: {:?}", owned_to_etf(value))
            }
            RunResult::Exception(
                pid,
                dreamvm_sched::InterpError::OwnedUncaughtException(exception),
            ) if pid == tracee_pid => {
                let (class, _, reason, stacktrace) = exception.into_parts();
                panic!(
                    "tracee raised {class:?}: {:?}, stacktrace: {:?}",
                    owned_to_etf(reason),
                    owned_to_etf(stacktrace)
                );
            }
            RunResult::Exception(pid, err) if pid == tracee_pid => panic!("tracee raised: {err:?}"),
            RunResult::Drained => {
                panic!(
                    "trace workload drained before terminal: alive={}, resident={:?}",
                    sched.is_alive(&tracee_pid),
                    sched.test_with_resident(&tracee_pid, |process| process.status.clone())
                );
            }
            _ => {}
        }
    }
    assert!(
        completed,
        "trace workload exceeded its existing scheduler budget"
    );

    // Read the tracer's mailbox in order (it never consumed).
    take_trace_messages(&mut sched, &tracer_pid)
}

/// Spawn a process that parks immediately (waits forever), so its mailbox
/// accumulates trace messages without being consumed.
fn spawn_parked(sched: &mut Scheduler) -> Pid {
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

// ---------------------------------------------------------------------------
// Assertion helpers -- pids pinned structurally
// ---------------------------------------------------------------------------

/// Assert `t` is a pid (structural pin: the exact pid number is not asserted).
fn assert_is_pid(t: &Term) {
    assert!(matches!(t, Term::Pid(_)), "expected a pid, got {t:?}");
}

fn assert_atom(t: &Term, expected: &str) {
    match t {
        Term::Atom(a) => assert_eq!(a.as_str(), expected, "atom mismatch"),
        other => panic!("expected atom {expected}, got {other:?}"),
    }
}

/// Assert a `{trace, Pid, call, {trace_matchspec, classify, [Arg]}}` tuple,
/// returning nothing -- just validates the shape + the single integer arg.
fn assert_call(t: &Term, expected_arg: i64, expected_appended: Option<&str>) {
    let Term::Tuple(elems) = t else {
        panic!("expected trace tuple, got {t:?}");
    };
    let want_len = if expected_appended.is_some() { 5 } else { 4 };
    assert_eq!(elems.len(), want_len, "call tuple arity: {t:?}");
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "call");
    // mfa_tuple: {trace_matchspec, classify, [Arg]}
    let Term::Tuple(mfa) = &elems[3] else {
        panic!("expected mfa tuple, got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3);
    assert_atom(&mfa[0], "trace_matchspec");
    assert_atom(&mfa[1], "classify");
    // args list [Arg]
    let (cell_h, cell_t) = single_arg(&mfa[2]);
    assert!(integer(cell_h) == expected_arg, "arg: {:?}", cell_h);
    assert!(matches!(cell_t, Term::Nil), "args must be single-element");
    if let Some(app) = expected_appended {
        assert_atom(&elems[4], app);
    }
}

/// Assert `t` is `{trace, Pid, return_to, {trace_matchspec, run_classify, 0}}`
/// -- the `return_to` event the traced classify/1 produces when it returns to
/// its caller `run_classify/0`.
fn assert_return_to(t: &Term) {
    let Term::Tuple(elems) = t else {
        panic!("expected return_to tuple, got {t:?}");
    };
    assert_eq!(elems.len(), 4, "return_to tuple arity: {t:?}");
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "return_to");
    assert_caller_mfa(&elems[3], "trace_matchspec", "run_classify", 0);
}

fn assert_return_from(t: &Term, expected_ret: &str) {
    let Term::Tuple(elems) = t else {
        panic!("expected return_from tuple, got {t:?}");
    };
    assert_eq!(elems.len(), 5, "return_from tuple arity: {t:?}");
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "return_from");
    let Term::Tuple(mfa) = &elems[3] else {
        panic!("expected mfa tuple");
    };
    assert_eq!(mfa.len(), 3);
    assert_atom(&mfa[0], "trace_matchspec");
    assert_atom(&mfa[1], "classify");
    assert!(integer(&mfa[2]) == 1, "arity must be 1");
    assert_atom(&elems[4], expected_ret);
}

/// Extract the head + shape of a `{trace, Pid, call, {M,F,[Arg]}, Appended}`
/// 5-tuple, validating the leading 4 elements and the integer arg, and
/// returning the appended (5th) element for the caller to assert.
fn call_appended(t: &Term, expected_arg: i64) -> Term {
    let Term::Tuple(elems) = t else {
        panic!("expected trace tuple, got {t:?}");
    };
    assert_eq!(
        elems.len(),
        5,
        "call tuple must carry an appended term: {t:?}"
    );
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "call");
    let Term::Tuple(mfa) = &elems[3] else {
        panic!("expected mfa tuple, got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3);
    assert_atom(&mfa[0], "trace_matchspec");
    assert_atom(&mfa[1], "classify");
    let (cell_h, _) = single_arg(&mfa[2]);
    assert!(integer(cell_h) == expected_arg, "arg: {cell_h:?}");
    elems[4].clone()
}

/// Assert an `{M, F, Arity}` caller MFA tuple equals `{Mod, Fun, Arity}`.
fn assert_caller_mfa(t: &Term, m: &str, f: &str, a: i64) {
    let Term::Tuple(mfa) = t else {
        panic!("expected caller MFA tuple, got {t:?}");
    };
    assert_eq!(mfa.len(), 3, "caller MFA must be a 3-tuple: {t:?}");
    assert_atom(&mfa[0], m);
    assert_atom(&mfa[1], f);
    assert!(integer(&mfa[2]) == a, "caller arity: {:?}", mfa[2]);
}

/// Read a binary term as a UTF-8 string for content assertions.
fn binary_to_string(t: &Term) -> String {
    match t {
        Term::Binary(b) => String::from_utf8_lossy(b).into_owned(),
        other => panic!("expected a binary, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// The match spec terms (built to match the OTP-probed scenarios)
// ---------------------------------------------------------------------------

fn ms_guard_gate() -> Term {
    // [{['$1'], [{'>','$1',0}], []}]
    let head = list(vec![atom("$1")]);
    let guard = list(vec![tuple(vec![atom(">"), atom("$1"), int(0)])]);
    let body = Term::Nil;
    list(vec![tuple(vec![head, guard, body])])
}

fn ms_return_trace() -> Term {
    // [{'_', [], [{return_trace}]}]
    let head = atom("_");
    let guard = Term::Nil;
    let body = list(vec![tuple(vec![atom("return_trace")])]);
    list(vec![tuple(vec![head, guard, body])])
}

fn ms_message() -> Term {
    // [{'_', [], [{message, matched}]}]
    let head = atom("_");
    let guard = Term::Nil;
    let body = list(vec![tuple(vec![atom("message"), atom("matched")])]);
    list(vec![tuple(vec![head, guard, body])])
}

fn ms_message_false() -> Term {
    // [{['$1'], [{'<','$1',0}], [{message, false}]}]
    let head = list(vec![atom("$1")]);
    let guard = list(vec![tuple(vec![atom("<"), atom("$1"), int(0)])]);
    let body = list(vec![tuple(vec![atom("message"), atom("false")])]);
    list(vec![tuple(vec![head, guard, body])])
}

fn ms_caller() -> Term {
    // [{'_', [], [{message, {caller}}]}]
    // The `{caller}` action yields the {M,F,Arity} of the function that
    // CALLED the traced classify/1 -- here run_classify/0.
    let head = atom("_");
    let guard = Term::Nil;
    let body = list(vec![tuple(vec![
        atom("message"),
        tuple(vec![atom("caller")]),
    ])]);
    list(vec![tuple(vec![head, guard, body])])
}

fn ms_fprof_cp() -> Term {
    // [{'_', [], [{message, {{cp, {caller}}}}]}]
    // fprof's EXACT trace match-spec (`fprof.erl:2125`): the `{message, X}`
    // action sets the call event's 5th element to `X`. Here `X` is the
    // match-spec tuple CONSTRUCTOR `{{cp, {caller}}}` -- the OUTER double brace
    // is the constructor escape (OTP: "tuples are written {{ ... }}"), so it
    // builds the 2-tuple `{cp, CallerMFA}` where the inner `{caller}` resolves
    // to the caller's MFA at eval time. fprof rebuilds the call graph from this
    // `{cp, CP}` annotation + `return_to` events.
    let head = atom("_");
    let guard = Term::Nil;
    // The message value `{{cp, {caller}}}`: a 1-tuple (the constructor escape)
    // wrapping `{cp, {caller}}`; the inner `{caller}` stays a 1-tuple form.
    let cp_construct = tuple(vec![tuple(vec![atom("cp"), tuple(vec![atom("caller")])])]);
    let body = list(vec![tuple(vec![atom("message"), cp_construct])]);
    list(vec![tuple(vec![head, guard, body])])
}

fn ms_exception_trace() -> Term {
    // [{'_', [], [{exception_trace}]}]
    // `dbg:tpl(M, F, x)`'s expansion. A superset of `{return_trace}`: a normal
    // return emits `return_from`, an exception unwinding through the frame emits
    // `exception_from` with `{Class, Value}`.
    let head = atom("_");
    let guard = Term::Nil;
    let body = list(vec![tuple(vec![atom("exception_trace")])]);
    list(vec![tuple(vec![head, guard, body])])
}

fn ms_process_dump() -> Term {
    // [{'_', [], [{message, {process_dump}}]}]
    // The `{process_dump}` action yields a text-backtrace binary.
    let head = atom("_");
    let guard = Term::Nil;
    let body = list(vec![tuple(vec![
        atom("message"),
        tuple(vec![atom("process_dump")]),
    ])]);
    list(vec![tuple(vec![head, guard, body])])
}

fn ms_enable_return_to() -> Term {
    // [{'_', [], [{enable_trace, return_to}]}]
    // The `{enable_trace, Flag}` action turns the `return_to` trace flag ON for
    // the calling process. After classify/1's call event, the process gains
    // F_TRACE_RETURN_TO, so each classify/1 returning to run_classify/0 emits a
    // `return_to` event -- including the triggering classify(5), since the
    // return happens after the flag is applied.
    let head = atom("_");
    let guard = Term::Nil;
    let body = list(vec![tuple(vec![atom("enable_trace"), atom("return_to")])]);
    list(vec![tuple(vec![head, guard, body])])
}

fn ms_disable_call() -> Term {
    // [{'_', [], [{disable_trace, call}]}]
    // The `{disable_trace, Flag}` action turns the `call` trace flag OFF for the
    // calling process. OTP applies it AFTER the current call event (so
    // classify(5) still emits), then subsequent classify/1 calls find the flag
    // cleared and emit nothing.
    let head = atom("_");
    let guard = Term::Nil;
    let body = list(vec![tuple(vec![atom("disable_trace"), atom("call")])]);
    list(vec![tuple(vec![head, guard, body])])
}

fn ms_silent_true() -> Term {
    // [{'_', [], [{silent, true}]}]
    // The `{silent, true}` action sets F_TRACE_SILENT on the calling process.
    // Unlike disable_trace(call), OTP RE-READS the tracee flags AFTER running the
    // match spec (`erl_trace.c:1280`: `tracee_flags = ref->flags`) and then
    // `if (tracee_flags & F_TRACE_SILENT) return 0;` -- so the freshly-set silent
    // flag SUPPRESSES the CURRENT triggering call event, not just the next.
    let head = atom("_");
    let guard = Term::Nil;
    let body = list(vec![tuple(vec![atom("silent"), atom("true")])]);
    list(vec![tuple(vec![head, guard, body])])
}

// ---------------------------------------------------------------------------
// Oracle tests
// ---------------------------------------------------------------------------

/// `{enable_trace, return_to}` (self form) arms `return_to` tracing on the
/// calling process from within the traced call. OTP 29.0.5 (probed): all three
/// classify/1 calls emit a `call` event followed by a `return_to` to
/// `run_classify/0` -- 6 messages, the triggering classify(5) included (the
/// flag is applied after the call event but before the return).
///
/// OTP source: `erl_db_util.c:2824` `matchEnableTrace` ->
/// `update_tracee_flags(c_p, ..., 0, F_TRACE_RETURN_TO)`; `erl_trace.c:1280`
/// re-reads the post-PAM flags so the current frame's return is armed.
#[test]
fn oracle_enable_trace_return_to_arms_return_to() {
    let msgs = run_scenario(ms_enable_return_to());
    assert_eq!(
        msgs.len(),
        6,
        "expected 3 call + 3 return_to (enable_trace(return_to)); got {msgs:?}"
    );
    assert_call(&msgs[0], 5, None);
    assert_return_to(&msgs[1]);
    assert_call(&msgs[2], 0, None);
    assert_return_to(&msgs[3]);
    assert_call(&msgs[4], -3, None);
    assert_return_to(&msgs[5]);
}

/// `{disable_trace, call}` (self form) turns `call` tracing OFF mid-stream. OTP
/// 29.0.5 (probed): only the triggering classify(5) emits a `call` event (the
/// flag is cleared AFTER the current event); the subsequent classify(0) /
/// classify(-3) find `call` disabled and emit nothing -- 1 message total.
///
/// OTP source: `erl_db_util.c:2850` `matchDisableTrace` ->
/// `update_tracee_flags(c_p, ..., F_TRACE_CALLS, 0)`; the breakpoint gate then
/// skips the cleared process on later calls.
#[test]
fn oracle_disable_trace_call_stops_after_first() {
    let msgs = run_scenario(ms_disable_call());
    assert_eq!(
        msgs.len(),
        1,
        "expected only classify(5)'s call event (disable_trace(call)); got {msgs:?}"
    );
    assert_call(&msgs[0], 5, None);
}

/// `{silent, true}` (self form) SUPPRESSES the current triggering call event,
/// not merely subsequent ones. This is the one match-spec action whose flag OTP
/// re-reads post-PAM and applies to the current event -- distinct from
/// disable_trace(call), which still emits the triggering call.
///
/// OTP 29.0.5 (probed live -- `erlang:trace_pattern(MFA, [{'_',[],[{silent,true}]}],
/// [local])` over a 3-call workload): the tracer receives ZERO messages. Empty
/// match spec -> 3 messages; disable_trace(call) -> 1 (current fires). OTP source:
/// `matchSilent` (`erl_db_util.c:3004`) sets F_TRACE_SILENT on the session ref;
/// `erts_call_trace` re-reads `tracee_flags = ref->flags` after
/// `erts_match_set_run_trace` (`erl_trace.c:1280`) and returns 0 (no message) when
/// F_TRACE_SILENT is now set (`erl_trace.c:1288`).
///
/// FIXED. `emit_call_event_ms_silent` now decides the current event from the
/// POST-PAM silent state (`silent_before` -> `silent_now` re-read) rather than
/// the pre-PAM `already_silent` flag, mirroring OTP's re-read of
/// `tracee_flags = ref->flags` at `erl_trace.c:1281` followed by the
/// `if (tracee_flags & F_TRACE_SILENT) return 0;` at `erl_trace.c:1288`. So a
/// `{silent, true}` firing on this call suppresses this call's message, giving
/// the OTP-observed `msgs.len() == 0`.
#[test]
fn oracle_silent_true_suppresses_current_event() {
    let msgs = run_scenario(ms_silent_true());
    assert_eq!(
        msgs.len(),
        0,
        "OTP suppresses the triggering call event when {{silent, true}} fires \
         (post-PAM flag re-read); got {msgs:?}"
    );
}

/// Cross-process `{enable_trace, P, Flag}` (3-arg form): the action sets the
/// flag on a DIFFERENT process P's PCB. OTP 29.0.5 (probed): `enable_trace(B,
/// call)` from within process A's traced call sets `call` on B
/// (`trace_info(B, flags) -> {flags,[call]}`); the observable is B's flag state
/// (OTP does not retroactively trace B's already-running breakpoints). This
/// pins the flag mutation: B starts with no trace flags and gains exactly
/// `TRACE_CALLS` after A runs the action.
///
/// OTP source: `erl_db_util.c:2835` `matchEnableTrace2` ->
/// `set_tracee_flags(tmpp, ..., 0, F_TRACE_CALLS)` on the looked-up process.
#[test]
fn oracle_enable_trace_cross_process_sets_target_flags() {
    let (mut sched, module) = build_sched();
    let tracer_pid = spawn_parked(&mut sched);
    // B: a parked process whose PCB flags we assert on. It never runs classify.
    let b_pid = spawn_parked(&mut sched);
    assert_eq!(
        sched
            .test_with_resident(&b_pid, |process| process.flags.trace_flags)
            .expect("B exists"),
        0,
        "B must start with no trace flags"
    );

    // [{'_', [], [{enable_trace, BPid, call}]}] -- the 3-arg P form with B's
    // literal pid as the target.
    let b_term = Term::Pid(b_pid.to_erly());
    let ms_term = {
        let head = atom("_");
        let guard = Term::Nil;
        let body = list(vec![tuple(vec![
            atom("enable_trace"),
            b_term,
            atom("call"),
        ])]);
        list(vec![tuple(vec![head, guard, body])])
    };
    install_pattern(&mut sched, ms_term);

    let run_fn = sched.atom_table().intern("run_classify").expect("intern");
    let tracee_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );
    sched
        .test_with_resident_mut_preserving_membership(&tracee_pid, |proc| {
            proc.flags.trace_flags |= dreamvm_trace::flags::TRACE_CALLS;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("tracee exists");
    {
        let vm = sched.vm_registries();
        let mut map = vm.trace.write().unwrap();
        publish_tracee(
            &mut map,
            &tracee_pid,
            &tracer_pid,
            dreamvm_trace::flags::TRACE_CALLS,
        );
    }

    for _ in 0..50_000 {
        match sched.run_one() {
            RunResult::Exited(pid, _, _) if pid == tracee_pid => break,
            RunResult::Exception(pid, err) if pid == tracee_pid => panic!("tracee raised: {err:?}"),
            RunResult::Drained => break,
            _ => {}
        }
    }

    // B gained exactly TRACE_CALLS from the cross-process enable_trace action.
    assert_eq!(
        sched
            .test_with_resident(&b_pid, |process| process.flags.trace_flags)
            .expect("B exists"),
        dreamvm_trace::flags::TRACE_CALLS,
        "enable_trace(B, call) must set TRACE_CALLS on B's PCB"
    );
}

/// A guard match spec gates whether the `call` event fires. OTP 29.0.5: only
/// `classify(5)` (N > 0) is traced -> exactly one `call` message.
#[test]
fn oracle_guard_gates_call_event() {
    let msgs = run_scenario(ms_guard_gate());
    assert_eq!(
        msgs.len(),
        1,
        "guard `N > 0` should trace only classify(5); got {msgs:?}"
    );
    assert_call(&msgs[0], 5, None);
}

/// `{return_trace}` emits a `return_from` carrying the return value after each
/// traced call. OTP 29.0.5: 6 messages, call+return_from interleaved.
#[test]
fn oracle_return_trace_emits_return_from() {
    let msgs = run_scenario(ms_return_trace());
    assert_eq!(
        msgs.len(),
        6,
        "expected 3 call + 3 return_from; got {msgs:?}"
    );
    assert_call(&msgs[0], 5, None);
    assert_return_from(&msgs[1], "positive");
    assert_call(&msgs[2], 0, None);
    assert_return_from(&msgs[3], "zero");
    assert_call(&msgs[4], -3, None);
    assert_return_from(&msgs[5], "negative");
}

/// `{message, X}` appends `X` to the `call` trace tuple (a 5-tuple). OTP
/// 29.0.5: 3 call messages, each ending in the atom `matched`.
#[test]
fn oracle_message_action_appends_match_spec_result() {
    let msgs = run_scenario(ms_message());
    assert_eq!(msgs.len(), 3, "expected 3 call messages; got {msgs:?}");
    assert_call(&msgs[0], 5, Some("matched"));
    assert_call(&msgs[1], 0, Some("matched"));
    assert_call(&msgs[2], -3, Some("matched"));
}

/// `{message, false}` suppresses the `call` event entirely (OTP: pam_result ==
/// am_false -> no message). The guard `N < 0` matches only `classify(-3)`, but
/// `{message,false}` suppresses even that. OTP 29.0.5: 0 messages.
#[test]
fn oracle_message_false_suppresses_call_event() {
    let msgs = run_scenario(ms_message_false());
    assert_eq!(
        msgs.len(),
        0,
        "`{{message,false}}` must suppress all call events; got {msgs:?}"
    );
}

/// `{caller}` appends the `{M, F, Arity}` of the function that called the
/// traced `classify/1`. The workload calls `classify/1` only from
/// `run_classify/0`, so every appended caller is `{trace_matchspec,
/// run_classify, 0}` -- the SELF-read of the running caller frame at the call
/// site, matching OTP 29.0.5 (probed: the appended term is
/// `{trace_matchspec, run_classify, 0}` for all three calls).
///
/// OTP source: `erl_db_util.c:2879` `matchCaller` reads `c_p->stop[0]` and
/// resolves it to `{Module, Function, Arity}` via `erts_find_function_from_pc`.
#[test]
fn oracle_caller_action_appends_caller_mfa() {
    let msgs = run_scenario(ms_caller());
    assert_eq!(msgs.len(), 3, "expected 3 call messages; got {msgs:?}");
    for (i, &arg) in [5i64, 0, -3].iter().enumerate() {
        let appended = call_appended(&msgs[i], arg);
        assert_caller_mfa(&appended, "trace_matchspec", "run_classify", 0);
    }
}

/// fprof's trace-layer contract: the `{message, {{cp, {caller}}}}` match-spec
/// combined with the `[call, return_to, arity]` flags produces the exact event
/// stream fprof rebuilds its call graph from. This is the DREAM half of the
/// trace-layer features fprof depends on (the full
/// `fprof:apply`/`profile`/`analyse` pipeline additionally needs port + file
/// I/O, which is out of the trace layer's scope -- see
/// `dreamvm/tests/fprof_differential_probe.rs`).
///
/// OTP 29.0.5 oracle (probed live, separate tracer + `[call,return_to,arity]`):
/// ```text
/// {trace,P,call,{M,classify,1},{cp,{M,run_classify,0}}}
/// {trace,P,return_to,{M,run_classify,0}}
/// ```
/// repeated for each of the three `classify/1` calls -- 3 call + 3 return_to.
/// The `arity` flag makes element 4 of the call event `{M,F,Arity}` (not args),
/// and element 5 is the `{cp, CallerMFA}` annotation.
///
/// OTP source: `fprof.erl:2125` (the match-spec) + `erl_trace.c::erts_trace_
/// return_to` (`return_to` delivery) + `erl_db_util.c:2879` (`{caller}`).
#[test]
fn oracle_fprof_cp_annotation_and_return_to() {
    use dreamvm_trace::flags::{TRACE_ARITY_ONLY, TRACE_CALLS, TRACE_RETURN_TO};

    let msgs = run_scenario_with_flags(
        ms_fprof_cp(),
        TRACE_CALLS | TRACE_RETURN_TO | TRACE_ARITY_ONLY,
    );

    // Partition into call events (5-tuples) and return_to events (4-tuples).
    let mut calls = Vec::new();
    let mut return_tos = Vec::new();
    for m in &msgs {
        let Term::Tuple(elems) = m else {
            panic!("trace event must be a tuple; got {m:?}");
        };
        match elems.get(2).and_then(|e| match e {
            Term::Atom(a) => Some(a.as_str().to_string()),
            _ => None,
        }) {
            Some(s) if s == "call" => calls.push(m.clone()),
            Some(s) if s == "return_to" => return_tos.push(m.clone()),
            other => panic!("unexpected trace event kind {other:?} in {m:?}"),
        }
    }

    assert_eq!(
        calls.len(),
        3,
        "expected 3 `call` events (classify/1 called 3x); got {msgs:?}"
    );
    assert_eq!(
        return_tos.len(),
        3,
        "expected 3 `return_to` events (one per traced call returning to \
         run_classify/0); got {msgs:?}"
    );

    // Every call event is {trace, Pid, call, {M,classify,1}, {cp, {M,run_classify,0}}}.
    for call in &calls {
        let Term::Tuple(elems) = &call else {
            unreachable!()
        };
        assert_eq!(
            elems.len(),
            5,
            "fprof call event must be a 5-tuple: {call:?}"
        );
        assert_atom(&elems[0], "trace");
        assert_is_pid(&elems[1]);
        assert_atom(&elems[2], "call");
        // element 4: {M, classify, 1} -- the `arity` flag yields the arity, not args.
        let Term::Tuple(mfa) = &elems[3] else {
            panic!("call MFA must be a tuple; got {:?}", elems[3]);
        };
        assert_eq!(mfa.len(), 3, "call MFA must be {{M,F,A}}: {:?}", elems[3]);
        assert_atom(&mfa[0], "trace_matchspec");
        assert_atom(&mfa[1], "classify");
        assert!(
            integer(&mfa[2]) == 1,
            "arity flag: MFA element must be the arity 1, not args; got {:?}",
            mfa[2]
        );
        // element 5: {cp, {trace_matchspec, run_classify, 0}}.
        let Term::Tuple(cp) = &elems[4] else {
            panic!(
                "call event element 5 must be the {{cp,_}} tuple; got {:?}",
                elems[4]
            );
        };
        assert_eq!(
            cp.len(),
            2,
            "cp annotation must be {{cp, MFA}}: {:?}",
            elems[4]
        );
        assert_atom(&cp[0], "cp");
        assert_caller_mfa(&cp[1], "trace_matchspec", "run_classify", 0);
    }

    // Every return_to event is {trace, Pid, return_to, {M, run_classify, 0}}.
    for rt in &return_tos {
        let Term::Tuple(elems) = &rt else {
            unreachable!()
        };
        assert_eq!(elems.len(), 4, "return_to event must be a 4-tuple: {rt:?}");
        assert_atom(&elems[0], "trace");
        assert_is_pid(&elems[1]);
        assert_atom(&elems[2], "return_to");
        assert_caller_mfa(&elems[3], "trace_matchspec", "run_classify", 0);
    }
}

/// `{process_dump}` appends a text-backtrace binary of the traced
/// process. Because the dump is allocator- and layout-dependent, the oracle
/// pins a non-empty binary containing the expected live-frame MFA names,
/// not byte-for-byte, matching `process_info(P, backtrace)`. The live caller
/// chain at the trace point is
/// `run_classify/0 -> classify/1`, so both frame names must appear.
///
/// OTP source: `erl_db_util.c:2756` `matchProcessDump` dumps `c_p` itself via
/// `print_process_info`; DREAM reuses the process-info backtrace builder.
#[test]
fn oracle_process_dump_action_appends_backtrace_binary() {
    let msgs = run_scenario(ms_process_dump());
    assert_eq!(msgs.len(), 3, "expected 3 call messages; got {msgs:?}");
    for (i, &arg) in [5i64, 0, -3].iter().enumerate() {
        let appended = call_appended(&msgs[i], arg);
        let dump = binary_to_string(&appended);
        assert!(!dump.is_empty(), "process_dump binary must be non-empty");
        // The running caller frame and its caller -- the live backtrace.
        assert!(
            dump.contains("trace_matchspec:run_classify/0"),
            "dump must name the caller frame run_classify/0; got:\n{dump}"
        );
    }
}

// ---------------------------------------------------------------------------
// `{exception_trace}` on-raise (`exception_from`)
// ---------------------------------------------------------------------------

/// Run a `boom/1`-tracing scenario: install the `{exception_trace}` pattern on
/// `{trace_matchspec, boom, 1}` and run `entry_fn` (`run_boom_caught/0` or
/// `run_boom_uncaught/0`), returning the tracer's ordered mailbox. Unlike
/// `run_scenario`, an UNCAUGHT exception terminating the tracee is an expected
/// end (the trace events are emitted during the unwind, before the exit).
fn run_boom(entry_fn: &str) -> Vec<Term> {
    use std::sync::atomic::Ordering;

    let (mut sched, module) = build_sched();
    let tracer_pid = spawn_parked(&mut sched);

    let program = compile_pattern(&mut sched, ms_exception_trace());
    // Install the exception_trace pattern on boom/1.
    {
        let vm = sched.vm_registries();
        {
            let mut map = vm.trace.write().unwrap();
            let reg = map.get_or_default_mut(0 /* SESSION_DEFAULT */);
            reg.local_patterns.insert(
                MfaKey {
                    module: "trace_matchspec".to_string(),
                    function: "boom".to_string(),
                    arity: 1,
                },
                MatchSpecValue::MatchSpec(program),
            );
        }
        vm.sessions_with_patterns.fetch_add(1, Ordering::Relaxed);
    }

    let run_fn = sched.atom_table().intern(entry_fn).expect("intern");
    let tracee_pid = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    sched
        .test_with_resident_mut_preserving_membership(&tracee_pid, |proc| {
            proc.flags.trace_flags |= dreamvm_trace::flags::TRACE_CALLS;
            proc.flags.tracer = Some(tracer_pid.clone());
        })
        .expect("tracee exists");
    {
        let vm = sched.vm_registries();
        let mut map = vm.trace.write().unwrap();
        publish_tracee(
            &mut map,
            &tracee_pid,
            &tracer_pid,
            dreamvm_trace::flags::TRACE_CALLS,
        );
    }

    for _ in 0..50_000 {
        match sched.run_one() {
            // Both a normal exit (caught) and an uncaught-exception exit end the
            // run: the trace events fired during the unwind, before termination.
            RunResult::Exited(pid, _, _) if pid == tracee_pid => break,
            RunResult::Exception(pid, _) if pid == tracee_pid => break,
            RunResult::Drained => break,
            _ => {}
        }
    }

    take_trace_messages(&mut sched, &tracer_pid)
}

/// Assert `t` is `{trace, Pid, call, {trace_matchspec, boom, [Arg]}}`.
fn assert_boom_call(t: &Term, expected_arg: i64) {
    let Term::Tuple(elems) = t else {
        panic!("expected trace tuple, got {t:?}");
    };
    assert_eq!(elems.len(), 4, "call tuple arity: {t:?}");
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "call");
    let Term::Tuple(mfa) = &elems[3] else {
        panic!("expected mfa tuple, got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3);
    assert_atom(&mfa[0], "trace_matchspec");
    assert_atom(&mfa[1], "boom");
    let (h, t2) = single_arg(&mfa[2]);
    assert!(integer(h) == expected_arg, "arg: {h:?}");
    assert!(matches!(t2, Term::Nil), "single-arg list");
}

/// Assert `t` is `{trace, Pid, exception_from, {trace_matchspec, boom, 1},
/// {error, {boom, N}}}` -- the OTP 29.0.5 shape.
fn assert_boom_exception_from(t: &Term, expected_n: i64) {
    let Term::Tuple(elems) = t else {
        panic!("expected exception_from tuple, got {t:?}");
    };
    assert_eq!(elems.len(), 5, "exception_from arity: {t:?}");
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "exception_from");
    // {trace_matchspec, boom, 1}
    let Term::Tuple(mfa) = &elems[3] else {
        panic!("expected mfa tuple, got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3);
    assert_atom(&mfa[0], "trace_matchspec");
    assert_atom(&mfa[1], "boom");
    assert!(integer(&mfa[2]) == 1, "arity must be 1");
    // {error, {boom, N}}
    let Term::Tuple(cv) = &elems[4] else {
        panic!("expected {{Class,Value}} tuple, got {:?}", elems[4]);
    };
    assert_eq!(
        cv.len(),
        2,
        "{{Class,Value}} must be a 2-tuple: {:?}",
        elems[4]
    );
    assert_atom(&cv[0], "error");
    let Term::Tuple(reason) = &cv[1] else {
        panic!("expected {{boom,N}} reason, got {:?}", cv[1]);
    };
    assert_eq!(reason.len(), 2, "reason must be {{boom, N}}: {:?}", cv[1]);
    assert_atom(&reason[0], "boom");
    assert!(
        integer(&reason[1]) == expected_n,
        "reason N: {:?}",
        reason[1]
    );
}

/// `{exception_trace}` on a CAUGHT raise: the exception unwinds past the armed
/// `boom/1` frame to the `try` in `run_boom_caught/0`. OTP 29.0.5:
/// ```text
/// {trace,P,call,{trace_matchspec,boom,[7]}}
/// {trace,P,exception_from,{trace_matchspec,boom,1},{error,{boom,7}}}
/// ```
#[test]
fn oracle_exception_trace_emits_exception_from_caught() {
    let msgs = run_boom("run_boom_caught");
    assert_eq!(
        msgs.len(),
        2,
        "expected call + exception_from; got {msgs:?}"
    );
    assert_boom_call(&msgs[0], 7);
    assert_boom_exception_from(&msgs[1], 7);
}

/// `{exception_trace}` on an UNCAUGHT raise: the exception propagates out of
/// `run_boom_uncaught/0` to process termination, firing `exception_from` on the
/// way. OTP 29.0.5 traces the same call + exception_from pair, reason
/// `{error, {boom, 9}}`.
#[test]
fn oracle_exception_trace_emits_exception_from_uncaught() {
    let msgs = run_boom("run_boom_uncaught");
    assert_eq!(
        msgs.len(),
        2,
        "expected call + exception_from; got {msgs:?}"
    );
    assert_boom_call(&msgs[0], 9);
    assert_boom_exception_from(&msgs[1], 9);
}

/// Regression: `{exception_trace}` is a strict superset of `{return_trace}` --
/// when the traced call RETURNS NORMALLY it must still emit `return_from`, not
/// `exception_from`. (Same OTP semantics the `oracle_return_trace_*` test pins
/// for `{return_trace}`; this guards that adding the on-raise half did not
/// regress the on-return half under the `{exception_trace}` action.)
#[test]
fn oracle_exception_trace_emits_return_from_on_normal_return() {
    // classify/1 never raises; trace it with {exception_trace}.
    let msgs = run_scenario(ms_exception_trace());
    assert_eq!(
        msgs.len(),
        6,
        "expected 3 call + 3 return_from; got {msgs:?}"
    );
    assert_call(&msgs[0], 5, None);
    assert_return_from(&msgs[1], "positive");
    assert_call(&msgs[2], 0, None);
    assert_return_from(&msgs[3], "zero");
    assert_call(&msgs[4], -3, None);
    assert_return_from(&msgs[5], "negative");
}

fn integer(value: &Term) -> i64 {
    match value {
        Term::SmallInteger(value) => i64::from(*value),
        Term::Integer(value) => i64::from(*value),
        other => panic!("expected integer, got {other:?}"),
    }
}
fn single_arg(value: &Term) -> (&Term, &Term) {
    let Term::List { elements, tail } = value else {
        panic!("expected args list, got {value:?}")
    };
    assert_eq!(elements.len(), 1, "single-arg list");
    (&elements[0], tail.as_ref())
}
fn take_trace_messages(scheduler: &mut Scheduler, tracer: &Pid) -> Vec<Term> {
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

/// Produce the match-spec source in this scheduler's real destination heap,
/// then use the same selected compiler whose program the interpreter accepts.
fn compile_pattern(
    scheduler: &mut Scheduler,
    term: Term,
) -> dreamvm_trace::registry::SelectedTraceMatchProgramRef {
    struct PreparedInput(dreamvm_etf::SelectedEtfTermBuildRecipe);
    impl dreamvm_error::ResumeRecipe for PreparedInput {
        fn resume(
            self: Box<Self>,
            context: &mut dreamvm_error::ResumeContext<'_>,
        ) -> Result<dreamvm_error::ResumeDisposition, dreamvm_error::ResumeFailure> {
            let plan = self.0.prepare_plan().map_err(|_| {
                dreamvm_error::ResumeFailure::new(dreamvm_error::ResumeFailureKind::Build, false)
            })?;
            context.return_prepared_term(plan)
        }
    }
    let recipe = dreamvm_etf::SelectedEtfTermBuildRecipe::from_structurally_validated(
        &term,
        scheduler.vm_identity_domain(),
        dreamvm_etf::SelectedEtfTermBuildLimits::new(100_000, 4 * 1024 * 1024),
    )
    .expect("prepare exact VM match-spec input");
    let coroutine = dreamvm_fiber::TestCoroutine::new(move |_yielder, ()| {
        dreamvm_error::TrapCompletion::Resume(Box::new(PreparedInput(recipe)))
    });
    let pid = dreamvm_sched::fiber::spawn_fiber(
        scheduler,
        dreamvm_fiber::FiberFuture::new(coroutine, "match-spec-input".to_owned()),
    );
    let mut source = None;
    for _ in 0..2_000 {
        match scheduler.run_one() {
            RunResult::Exited(exited, dreamvm_sched::SchedulerExitReason::Normal, value)
                if exited == pid =>
            {
                source = Some(value);
                break;
            }
            RunResult::Exception(exited, error) if exited == pid => {
                panic!("match-spec input producer raised: {error:?}")
            }
            _ => {}
        }
    }
    let mut compiler = dreamvm_ets::SelectedTraceMatchCompileWorkspace::new(
        source.expect("match-spec input producer completes"),
        dreamvm_bif_traits::TraceMatchSpecTarget::Call,
    );
    loop {
        match compiler.resume(64).expect("compile actual match-spec") {
            dreamvm_ets::SelectedTraceMatchCompileProgress::Pending { .. } => {}
            dreamvm_ets::SelectedTraceMatchCompileProgress::NeedCapacity { required, .. } => {
                compiler
                    .reserve_capacity(required)
                    .expect("reserve canonical compiler storage")
            }
            dreamvm_ets::SelectedTraceMatchCompileProgress::Ready { program, .. } => {
                return dreamvm_trace::registry::SelectedTraceMatchProgramRef::new(program);
            }
        }
    }
}

fn publish_tracee(
    registries: &mut dreamvm_trace::registry::SessionMap,
    tracee: &Pid,
    tracer: &Pid,
    flags: u32,
) {
    use dreamvm_trace::registry::{
        SelectedTraceDestination, SelectedTraceeAssociation, SelectedTraceePublication,
    };
    let reservation = registries
        .reserve_selected_tracee(0, 1)
        .expect("reserve selected tracee membership");
    let displaced = registries
        .publish_selected_tracee(
            &reservation,
            tracee.clone(),
            SelectedTraceePublication::Set {
                flags,
                association: SelectedTraceeAssociation::Direct(SelectedTraceDestination::Process(
                    tracer.clone(),
                )),
            },
        )
        .expect("publish selected tracee membership");
    assert!(
        displaced.is_none(),
        "fresh tracee has no previous association"
    );
}
