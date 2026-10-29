#![cfg(feature = "beam")]

//! `dbg:tpl` LOCAL-TAIL-CALL trace oracle (observability O5).
//!
//! Companion to `dbg_trace_smoke_oracle.rs`. That oracle reaches the traced
//! function via a NON-tail `call` (`_ = step(N)`); this one reaches it via a
//! LOCAL TAIL call (`drive(N) -> step(N)`, which the compiler emits as
//! `call_only` / `call_last`).
//!
//! ## The bug this oracle pins
//!
//! OTP's `[local]` breakpoint (`dbg:tpl`) fires on EVERY call into the
//! patterned MFA -- the breakpoint sits on the function's code, not the
//! call-site, so the tail/non-tail distinction is irrelevant
//! (`erts_generic_breakpoint`, `beam_bp.c`). DREAM's local tail-call opcode
//! (`op_call_only`) previously emitted nothing: it jumped to the callee without
//! running the call-trace seam. So `dbg:tpl` + `recon` + `et_collector` local
//! tracing silently delivered ZERO messages for any function reached via a
//! local tail call -- a hard divergence (OTP delivers the `call` event).
//!
//! Differential captured live from OTP 29.0.5 by running the committed
//! `tpl_tail_call` fixture under `escript`:
//!
//! `run/0` -- match spec `[{'_',[],[]}]` (the `dbg:tpl(M,F,[])` default):
//! | # | message                                          |
//! | - | ------------------------------------------------ |
//! | 0 | `{trace, W, call, {tpl_tail_call, step, [5]}}`   |
//! | 1 | `{trace, W, call, {tpl_tail_call, step, [0]}}`   |
//! | 2 | `{trace, W, call, {tpl_tail_call, step, [-3]}}`  |
//!
//! `run_rt/0` -- match spec `[{'_',[],[{return_trace}]}]` (proves the synthetic
//! tail-trace return frame fires `return_from` and re-returns cleanly):
//! | # | message                                                       |
//! | - | ------------------------------------------------------------- |
//! | 0 | `{trace, W, call, {tpl_tail_call, step, [5]}}`                |
//! | 1 | `{trace, W, return_from, {tpl_tail_call, step, 1}, positive}` |
//! | 2 | `{trace, W, call, {tpl_tail_call, step, [0]}}`                |
//! | 3 | `{trace, W, return_from, {tpl_tail_call, step, 1}, zero}`     |
//! | 4 | `{trace, W, call, {tpl_tail_call, step, [-3]}}`               |
//! | 5 | `{trace, W, return_from, {tpl_tail_call, step, 1}, negative}` |
//!
//! OTP source: `lib/runtime_tools/src/dbg.erl` (tpl/4 -> trace_pattern),
//! `erts/emulator/beam/beam_bp.c` (erts_generic_breakpoint -- the local bp),
//! `erts/emulator/beam/erl_trace.c` (erts_call_trace / erts_trace_return).

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_etf::owned_to_etf;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;

/// Load `tpl_tail_call.beam`, run the named 0-arity entry, and return the
/// collected trace-message list (the entry's return value).
fn run_entry(entry_name: &str) -> Vec<Term> {
    let bytes = dreamvm_test_fixtures::fixture_bytes("tpl_tail_call");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    for name in ["erlang", "lists"] {
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes(name)
            .expect("committed pinned trace dependency");
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse pinned trace dependency");
        let dependency = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower pinned trace dependency");
        sched
            .activate_portable_module(Arc::new(dependency))
            .expect("activate exact trace dependency owner");
    }
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");

    let run_fn = sched.atom_table().intern(entry_name).expect("intern entry");
    let entry = sched.spawn_activated_module(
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
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                result = Some(owned_to_etf(value).expect("portable trace result"));
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("tpl_tail_call:{entry_name}/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("tpl_tail_call:{entry_name}/0 raised: {err:?}");
            }
            RunResult::Drained => sched.park_for_io_public(1),
            _ => {}
        }
    }

    let value = result.unwrap_or_else(|| panic!("tpl_tail_call:{entry_name}/0 never returned"));
    term_list_to_vec(&value)
}

fn term_list_to_vec(t: &Term) -> Vec<Term> {
    match t {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.clone(),
        other => panic!("expected a proper list, got {other:?}"),
    }
}

fn assert_atom(t: &Term, expected: &str) {
    match t {
        Term::Atom(a) => assert_eq!(a.as_str(), expected, "atom mismatch"),
        other => panic!("expected atom {expected}, got {other:?}"),
    }
}

fn assert_is_pid(t: &Term) {
    assert!(matches!(t, Term::Pid(_)), "expected a pid, got {t:?}");
}

/// Assert `{trace, W, call, {tpl_tail_call, step, [Arg]}}` (the 4-tuple shape
/// of a plain `call` event -- no `{message,_}` action, so no 5th element).
fn assert_call(t: &Term, expected_arg: i64) {
    let Term::Tuple(elems) = t else {
        panic!("expected call trace tuple, got {t:?}");
    };
    assert_eq!(elems.len(), 4, "call tuple must be a 4-tuple: {t:?}");
    assert_atom(&elems[0], "trace");
    assert_is_pid(&elems[1]);
    assert_atom(&elems[2], "call");
    let Term::Tuple(mfa) = &elems[3] else {
        panic!("expected MFA tuple, got {:?}", elems[3]);
    };
    assert_eq!(mfa.len(), 3);
    assert_atom(&mfa[0], "tpl_tail_call");
    assert_atom(&mfa[1], "step");
    let Term::List { elements, tail } = &mfa[2] else {
        panic!("expected args list, got {:?}", mfa[2]);
    };
    assert_eq!(elements.len(), 1, "step/1 takes a single arg");
    let arg = match &elements[0] {
        Term::SmallInteger(value) => i64::from(*value),
        Term::Integer(value) => i64::from(*value),
        other => panic!("expected integer call arg, got {other:?}"),
    };
    assert_eq!(arg, expected_arg, "call arg mismatch");
    assert!(
        matches!(tail.as_ref(), Term::Nil),
        "step/1 takes a proper args list"
    );
}

/// Assert `{trace, W, return_from, {tpl_tail_call, step, 1}, Tag}`.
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
    assert_atom(&mfa[0], "tpl_tail_call");
    assert_atom(&mfa[1], "step");
    assert!(
        matches!(mfa[2], Term::SmallInteger(1)),
        "step arity must be 1"
    );
    assert_atom(&elems[4], expected_tag);
}

/// `dbg:tpl(M,F,[])` (empty match spec) on a function reached via a LOCAL TAIL
/// call must deliver the three `call` events OTP 29.0.5 delivers. This is the
/// core regression: `op_call_only` dropped them all.
#[test]
fn tpl_tail_call_emits_call_events() {
    let msgs = run_entry("run");
    assert_eq!(
        msgs.len(),
        3,
        "expected 3 call events for 3 tail calls (OTP 29.0.5); got {msgs:?}"
    );
    assert_call(&msgs[0], 5);
    assert_call(&msgs[1], 0);
    assert_call(&msgs[2], -3);
}

/// `[{return_trace}]` on a function reached via a LOCAL TAIL call must deliver
/// the interleaved `call` + `return_from` sequence OTP 29.0.5 delivers. Proves
/// the synthetic tail-trace return frame fires `return_from` and re-returns
/// through the real caller.
#[test]
fn tpl_tail_call_return_trace_matches_otp_29() {
    let msgs = run_entry("run_rt");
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
