//! `dbg:tpl` CROSS-MODULE-TAIL-CALL trace oracle (observability O5).
//!
//! Companion to `tpl_tail_call_oracle.rs` (local tail call) and
//! `dbg_trace_smoke_oracle.rs` (non-tail call). Here the traced function is
//! reached via a CROSS-MODULE tail call: `tpl_xmod_driver:drive(N) ->
//! tpl_xmod_callee:step(N)` compiles to `call_ext_only`, and a `[local]`
//! pattern on `{tpl_xmod_callee, step, 1}` must fire on it.
//!
//! DREAM's cross-module-tail user-module dispatch
//! (`op_call_ext_only_user_module_fallback`) previously skipped the call-trace
//! seam, dropping the `{trace, Pid, call, ...}` event -- the same class of bug
//! as the local `op_call_only` gap. OTP (per `erts_generic_breakpoint`) fires
//! the breakpoint regardless of the call shape.
//!
//! Differential captured live from OTP 29.0.1 by running the committed
//! `tpl_xmod_driver` + `tpl_xmod_callee` fixtures under `escript`:
//!   run/0    -> 3 `call` events
//!   run_rt/0 -> 3 `call` + 3 `return_from` (interleaved)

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

/// Load both fixtures, run `tpl_xmod_driver:<entry>/0`, return the collected
/// trace-message list.
fn run_entry(entry_name: &str) -> Vec<Term> {
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let lowerer = TableLowerer(&atom_table);

    let driver: DreamModule = lower(
        &dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("tpl_xmod_driver"))
            .expect("parse driver"),
        &lowerer,
        &bif_table,
    )
    .expect("lower driver");
    let callee: DreamModule = lower(
        &dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("tpl_xmod_callee"))
            .expect("parse callee"),
        &lowerer,
        &bif_table,
    )
    .expect("lower callee");

    let mut sched = Scheduler::new(atom_table, bif_table);
    sched.register_module(Arc::new(driver.clone()));
    sched.register_module(Arc::new(callee));

    let run_fn = sched.atom_table().intern(entry_name).expect("intern entry");
    let entry = sched.spawn(
        driver,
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
                panic!("tpl_xmod_driver:{entry_name}/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("tpl_xmod_driver:{entry_name}/0 raised: {err:?}");
            }
            RunResult::Drained => break,
            _ => {}
        }
    }

    let value = result.unwrap_or_else(|| panic!("tpl_xmod_driver:{entry_name}/0 never returned"));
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
    assert_atom(&mfa[0], "tpl_xmod_callee");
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
    assert_atom(&mfa[0], "tpl_xmod_callee");
    assert_atom(&mfa[1], "step");
    assert!(
        matches!(mfa[2].view(), ReprView::Int(1)),
        "step arity must be 1"
    );
    assert_atom(&elems[4], expected_tag);
}

/// `dbg:tpl(M,F,[])` on a function reached via a CROSS-MODULE TAIL call must
/// deliver the three `call` events OTP 29.0.1 delivers.
#[test]
fn tpl_xmod_tail_emits_call_events() {
    let msgs = run_entry("run");
    assert_eq!(
        msgs.len(),
        3,
        "expected 3 call events for 3 cross-module tail calls (OTP 29.0.1); got {msgs:?}"
    );
    assert_call(&msgs[0], 5);
    assert_call(&msgs[1], 0);
    assert_call(&msgs[2], -3);
}

/// `[{return_trace}]` on a function reached via a CROSS-MODULE TAIL call must
/// deliver the interleaved `call` + `return_from` sequence OTP 29.0.1 delivers.
#[test]
fn tpl_xmod_tail_return_trace_matches_otp_29() {
    let msgs = run_entry("run_rt");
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
