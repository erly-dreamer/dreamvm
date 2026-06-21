//! Bare `[local]` call-trace MESSAGE delivery oracle (observability O5).
//!
//! Companion to `dbg_trace_smoke_oracle.rs` and `tpl_tail_call_oracle.rs`. Both
//! of those install a real match-spec *list* (`[{'_',[],[...]}]`). This oracle
//! pins the BARE form -- `erlang:trace_pattern(MFA, true, [local])`, where the
//! second argument is the literal atom `true` (not a match-spec list), which is
//! what `dbg:tpl(M,F)` / `:recon_trace:calls/2` / `et:trace_me/5` install when
//! no match spec is supplied.
//!
//! ## The bug this oracle pins
//!
//! `erlang:trace_pattern({M,F,'_'}, true, [local])` + `erlang:trace(Pid, true,
//! [call])` delivered ZERO `{trace, Pid, call, {M,F,Args}}` messages to the
//! tracer in DREAM, while OTP 29.0.1 delivers one per matching call. The
//! mechanism behind `dbg:tpl`, `:recon`, `et_collector`, and `observer_cli`
//! call tracing -- all silently broken for the bare-pattern path. The match
//! count was correct (`{matched, _, N}`), but the per-call call-trace MESSAGE
//! emit to a process tracer never fired for a bare `true` `[local]` pattern.
//!
//! Differential captured live from OTP 29.0.1 (the committed `tpl_bare_local`
//! fixture, `run/0`):
//!
//! | # | message                                          |
//! | - | ------------------------------------------------ |
//! | 0 | `{trace, W, call, {tpl_bare_local, classify, [5]}}`  |
//! | 1 | `{trace, W, call, {tpl_bare_local, classify, [0]}}`  |
//! | 2 | `{trace, W, call, {tpl_bare_local, classify, [-3]}}` |
//!
//! Note the 4-tuple shape: a bare `true` pattern carries no `{message,_}`
//! action, so there is no 5th element (distinct from `dbg_trace_smoke`).
//!
//! OTP source: `erts/emulator/beam/erl_bif_trace.c` (trace_pattern_3, `local`
//! flag), `erts/emulator/beam/erl_trace.c` (erts_call_trace -- the emit).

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

/// Load `tpl_bare_local.beam`, run `run/0`, and return the collected trace
/// messages (the entry's return value, a proper list).
fn run_entry(entry_name: &str) -> Vec<Term> {
    let bytes = dreamvm_test_fixtures::fixture_bytes("tpl_bare_local");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table);
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern(entry_name).expect("intern entry");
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
                panic!("tpl_bare_local:{entry_name}/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("tpl_bare_local:{entry_name}/0 raised: {err:?}");
            }
            RunResult::Drained => break,
            _ => {}
        }
    }

    let value = result.unwrap_or_else(|| panic!("tpl_bare_local:{entry_name}/0 never returned"));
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

/// Assert `{trace, W, call, {tpl_bare_local, classify, [Arg]}}` -- the 4-tuple
/// shape of a plain `call` event (no `{message,_}` action, so no 5th element).
fn assert_call(t: &Term, expected_arg: i64) {
    let ReprView::Tuple(elems) = t.view() else {
        panic!("expected call trace tuple, got {t:?}");
    };
    assert_eq!(elems.len(), 4, "call tuple must be a 4-tuple: {t:?}");
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "call");
    let ReprView::Tuple(mfa) = elems[3].view() else {
        panic!("expected MFA tuple, got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3);
    assert_atom(&mfa[0], "tpl_bare_local");
    assert_atom(&mfa[1], "classify");
    let ReprView::Cons(h, tl) = mfa[2].view() else {
        panic!("expected args list, got {:?}", mfa[2]);
    };
    assert!(
        matches!(h.view(), ReprView::Int(n) if n == expected_arg),
        "call arg: {h:?}"
    );
    assert!(
        matches!(tl.view(), ReprView::Nil),
        "classify/1 takes a single arg"
    );
}

/// The bare `trace_pattern(MFA, true, [local])` form must deliver one `call`
/// event per matching non-tail local call, exactly as OTP 29.0.1 does.
#[test]
fn tpl_bare_local_emits_call_events() {
    let msgs = run_entry("run");
    assert_eq!(
        msgs.len(),
        3,
        "expected 3 call events for 3 local calls (OTP 29.0.1); got {msgs:?}"
    );
    assert_call(&msgs[0], 5);
    assert_call(&msgs[1], 0);
    assert_call(&msgs[2], -3);
}
