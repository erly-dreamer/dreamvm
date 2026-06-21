//! `:dbg` EMPTY-match-spec call-trace oracle (observability O5 residual).
//!
//! This pins the `dbg:tpl(M, F, [])` / `dbg:tp(M, F, [])` path: an EMPTY
//! match-spec list `[]`. OTP treats `[]` as the "shortway of specifying
//! `[{'_', [], []}]`" (`erts/emulator/beam/erl_bif_trace.c::
//! erts_bif_trace_pattern_helper` -- `if (is_nil(Pattern) || Pattern ==
//! am_true) { on = 1; }`): enable the call breakpoint with NO match program,
//! so every call to the MFA emits `{trace, Pid, call, MFA}` unconditionally.
//!
//! ## The residual this oracle closes
//!
//! `dbg_trace_smoke_oracle.rs` installs a NON-empty match-spec
//! (`[{'_', [], [...]}]`) carrying a real match program. The LIVE OTP `dbg`
//! server's default `dbg:tpl(M, F, [])` instead passes the EMPTY list `[]`.
//! DREAM previously routed `[]` through `MatchSpecValue::MatchSpec(nil)` -- a
//! zero-clause match program that matches NOTHING, so the per-call match-spec
//! evaluation returned `emit = false` and the trace message was silently
//! suppressed. A call traced through the live `:dbg` server (or `:recon`,
//! `observer_cli`, `et`) therefore delivered nothing to the user handler.
//!
//! The fix maps the empty list `[]` to `MatchSpecValue::Enable` in
//! `parse_match_spec` (`dreamvm-bif-erlang::trace`), matching OTP's `is_nil`
//! shortcut: trace unconditionally, no match program. A NON-empty list stays a
//! real per-call match-spec.
//!
//! ## Expected sequence (probed against OTP 29.0.1)
//!
//! `dbg_tpl_empty_ms:run/0` returns the tracer's collected messages in order.
//! With the empty match-spec `[]` there is no `{message,_}` / `{return_trace}`
//! action, so the single traced call yields exactly ONE 4-tuple:
//!
//! | # | message                                              |
//! | - | ---------------------------------------------------- |
//! | 0 | `{trace, W, call, {dbg_tpl_empty_ms, step, [7]}}`    |
//!
//! Captured live from OTP 29.0.1 by running the committed fixture under
//! `escript`. DREAM must reproduce it.
//!
//! ## Failing-first
//!
//! Before the `parse_match_spec` fix this test FAILS: `run/0` returns `[]`
//! (the tracer received no `call` message) instead of the single-element
//! sequence. The same fixture run under OTP 29.0.1 returns the one-element
//! list, so the divergence is real, not a harness artefact.
//!
//! OTP source: `lib/runtime_tools/src/dbg.erl` (tpl/4 -> trace:function ->
//! erts_internal:trace_pattern), `erts/emulator/beam/erl_bif_trace.c`
//! (`erts_bif_trace_pattern_helper`, the `is_nil(Pattern)` shortway).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{AtomLowerer, DreamModule, lower};
use dreamvm_process::{ExitReason, SpawnOpts};
use dreamvm_sched::{EntryPoint, RunResult, Scheduler};
use dreamvm_term::{ReprView, Term};

struct TableLowerer<'a>(&'a AtomTable);

impl AtomLowerer for TableLowerer<'_> {
    fn lower_atom(&self, atom: &erly_symbols::Atom) -> dreamvm_term::AtomIndex {
        self.0.intern(atom.as_str()).expect("atom table cap")
    }
}

/// Load `dbg_tpl_empty_ms.beam`, run `run/0`, and return the message list the
/// fixture's tracer collected (the `run/0` return value).
fn run_smoke() -> Vec<Term> {
    let bytes = dreamvm_test_fixtures::fixture_bytes("dbg_tpl_empty_ms");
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

    let mut result: Option<Term> = None;
    for _ in 0..1_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, ExitReason::Normal, value) if pid == entry => {
                result = Some(value);
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("dbg_tpl_empty_ms:run/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("dbg_tpl_empty_ms:run/0 raised: {err:?}");
            }
            RunResult::Drained => break,
            _ => {}
        }
    }

    let value = result.expect("dbg_tpl_empty_ms:run/0 never returned");
    term_list_to_vec(&value)
}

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

/// Assert `{trace, W, call, {dbg_tpl_empty_ms, step, [Arg]}}` -- a 4-tuple,
/// since the empty match-spec carries no `{message,_}` action (no 5th element).
fn assert_call(t: &Term, expected_arg: i64) {
    let ReprView::Tuple(elems) = t.view() else {
        panic!("expected call trace tuple, got {t:?}");
    };
    assert_eq!(
        elems.len(),
        4,
        "empty-MS call tuple must be a bare 4-tuple (no {{message,_}}): {t:?}"
    );
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "call");
    let ReprView::Tuple(mfa) = elems[3].view() else {
        panic!("expected MFA tuple, got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3);
    assert_atom(&mfa[0], "dbg_tpl_empty_ms");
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
}

/// `dbg:tpl(M, F, [])` -- the empty match-spec -- driven end-to-end through the
/// public `erlang:trace_pattern/3` + `erlang:trace/3` BIFs from BEAM bytecode
/// must deliver to the dedicated tracer the SINGLE unconditional `call` message
/// OTP 29.0.1 delivers for the same fixture. Fails on main (tracer gets `[]`);
/// passes after `parse_match_spec` maps `[]` to `Enable`.
#[test]
fn dbg_tpl_empty_ms_matches_otp_29() {
    let msgs = run_smoke();
    assert_eq!(
        msgs.len(),
        1,
        "empty match-spec `[]` must trace unconditionally: expected ONE \
         call message (OTP 29.0.1), got {msgs:?}"
    );
    assert_call(&msgs[0], 7);
}
