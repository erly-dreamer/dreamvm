//! End-to-end `:dbg` / `recon`-style trace oracle (observability O5).
//!
//! This is the O5 VALIDATION chunk: it proves O1 (match-spec evaluation),
//! O2 (event completeness / the trace tuple shapes), and O4e (the trace
//! match-spec actions) COMPOSE into a working `:dbg` / `:recon` surface that is
//! driven through the real public BIFs from BEAM bytecode -- not pre-installed
//! into the registry by the Rust harness (the way `trace_matchspec_oracle.rs`
//! does for the O1 engine in isolation).
//!
//! ## What "end-to-end" means here, and why it is stronger than O1's oracle
//!
//! The O1 oracle (`trace_matchspec_oracle.rs`) installs a trace pattern + the
//! tracee's PCB flags directly from Rust, then asserts the engine's output. It
//! proves the *evaluator* is correct. This O5 oracle instead loads a single
//! `.beam` (`dbg_trace_smoke`) whose `run/0` plays the role `:dbg` / `recon`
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
//! FIXTURE returns matches what OTP 29.0.1 produces for the SAME fixture,
//! message-for-message (pids pinned structurally, design section 7).
//!
//! ## The session-tracer gap this chunk fixed
//!
//! The full `:dbg` smoke (`dreamvm/tests/dbg_tracer_probe.rs`
//! `dbg_tracer_tpl_and_traced_call`) surfaced the real O5 gap:
//! `erts_internal:trace_session_create/3` ignored its `Tracer` argument, so
//! when `dbg:p(all,[call])` called `trace:process(Session, all, true, [call])`
//! -- with no `{tracer,_}` in the flag list -- the events fell through to the
//! API caller (the `dbg` server itself) rather than the session's dedicated
//! tracer process. The `dbg` server then reported "** dbg got garbage" for
//! every (otherwise well-formed) trace message. The fix stores the session
//! tracer at create time and resolves it in `apply_trace_spec`. This oracle
//! exercises the same delivery path via the legacy `{tracer, Pid}` flag (the
//! `recon_trace` model), which the same change keeps green.
//!
//! ## Expected sequence (probed against OTP 29.0.1)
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
//! Captured live from OTP 29.0.1 by running the committed fixture under
//! `escript` (see the chunk's commit message). DREAM must reproduce it.
//!
//! OTP source: `lib/runtime_tools/src/dbg.erl` (tpl/4 -> trace_pattern,
//! p/2 -> trace), `erts/emulator/beam/erl_db_util.c` (db_prog_match),
//! `erl_trace.c` (erts_call_trace / erts_trace_return).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

// ---------------------------------------------------------------------------
// Harness
// ---------------------------------------------------------------------------

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Load `dbg_trace_smoke.beam`, run `run/0`, and return the message list the
/// fixture's tracer collected (the `run/0` return value).
fn run_smoke() -> Vec<Term> {
    let bytes = dreamvm_test_fixtures::fixture_bytes("dbg_trace_smoke");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table);
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern run");
    let entry = sched.spawn(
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
            RunResult::Exited(pid, ExitReason::Normal, value) if pid == entry => {
                result = Some(value);
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("dbg_trace_smoke:run/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("dbg_trace_smoke:run/0 raised: {err:?}");
            }
            RunResult::Drained => break,
            _ => {}
        }
    }

    let value = result.expect("dbg_trace_smoke:run/0 never returned");
    term_list_to_vec(&value)
}

/// Materialise a proper Erlang list term into a `Vec<Term>` of its elements.
fn term_list_to_vec(t: &Term) -> Vec<Term> {
    let mut out = Vec::new();
    let mut cur = t.clone();
    loop {
        match cur.view() {
            ReprView::Nil => break,
            ReprView::Cons(h, tl) => {
                out.push(h.clone());
                cur = tl.clone();
            }
            other => panic!("expected a proper list, got {other:?}"),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Assertion helpers -- pids pinned structurally
// ---------------------------------------------------------------------------

fn assert_atom(t: &Term, expected: &str) {
    match t.view() {
        ReprView::Atom(a) => assert_eq!(a.atom().as_str(), expected, "atom mismatch"),
        other => panic!("expected atom {expected}, got {other:?}"),
    }
}

fn assert_is_pid(t: &Term) {
    assert!(
        matches!(t.view(), ReprView::Pid(_)),
        "expected a pid, got {t:?}"
    );
}

/// Assert `{trace, W, call, {dbg_trace_smoke, step, [Arg]}, traced}` (5-tuple --
/// the `{message, traced}` action appends the 5th element).
fn assert_call(t: &Term, expected_arg: i64) {
    let ReprView::Tuple(elems) = t.view() else {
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
    let ReprView::Tuple(mfa) = elems[3].view() else {
        panic!("expected MFA tuple, got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3);
    assert_atom(&mfa[0], "dbg_trace_smoke");
    assert_atom(&mfa[1], "step");
    let ReprView::Cons(h, tl) = mfa[2].view() else {
        panic!("expected args list, got {:?}", mfa[2]);
    };
    assert!(
        matches!(h.view(), ReprView::Int(n) if n == expected_arg),
        "call arg: {h:?}"
    );
    assert!(
        matches!(tl.view(), ReprView::Nil),
        "step/1 takes a single arg"
    );
    assert_atom(&elems[4], "traced");
}

/// Assert `{trace, W, return_from, {dbg_trace_smoke, step, 1}, Tag}` (the
/// `{return_trace}` action's 5-tuple carrying the return value).
fn assert_return_from(t: &Term, expected_tag: &str) {
    let ReprView::Tuple(elems) = t.view() else {
        panic!("expected return_from trace tuple, got {t:?}");
    };
    assert_eq!(elems.len(), 5, "return_from tuple arity: {t:?}");
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "return_from");
    let ReprView::Tuple(mfa) = elems[3].view() else {
        panic!("expected MFA tuple, got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3);
    assert_atom(&mfa[0], "dbg_trace_smoke");
    assert_atom(&mfa[1], "step");
    assert!(
        matches!(mfa[2].view(), ReprView::Int(1)),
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
/// 29.0.1 delivers for the same fixture.
#[test]
fn dbg_trace_smoke_matches_otp_29() {
    let msgs = run_smoke();
    assert_eq!(
        msgs.len(),
        6,
        "expected 3 call + 3 return_from interleaved (OTP 29.0.1); got {msgs:?}"
    );
    assert_call(&msgs[0], 5);
    assert_return_from(&msgs[1], "positive");
    assert_call(&msgs[2], 0);
    assert_return_from(&msgs[3], "zero");
    assert_call(&msgs[4], -3);
    assert_return_from(&msgs[5], "negative");
}
