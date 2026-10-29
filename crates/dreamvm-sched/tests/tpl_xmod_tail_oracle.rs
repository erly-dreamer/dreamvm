#![cfg(feature = "beam")]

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
//! Differential captured live from OTP 29.0.5 by running the committed
//! `tpl_xmod_driver` + `tpl_xmod_callee` fixtures under `escript`:
//!   run/0    -> 3 `call` events
//!   run_rt/0 -> 3 `call` + 3 `return_from` (interleaved)

use std::sync::Arc;

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;

/// Load both fixtures, run `tpl_xmod_driver:<entry>/0`, return the collected
/// trace-message list.
fn run_entry(entry_name: &str) -> Vec<Term> {
    let atom_table = AtomTable::default();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();

    let driver: DreamModule = lower(
        &dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("tpl_xmod_driver"))
            .expect("parse driver"),
        &bif_table,
    )
    .expect("lower driver");
    let callee: DreamModule = lower(
        &dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes("tpl_xmod_callee"))
            .expect("parse callee"),
        &bif_table,
    )
    .expect("lower callee");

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
    let driver = sched
        .activate_portable_module(Arc::new(driver))
        .expect("activate exact driver owner");
    sched
        .activate_portable_module(Arc::new(callee))
        .expect("activate exact callee owner");

    let run_fn = sched.atom_table().intern(entry_name).expect("intern entry");
    let entry = sched.spawn_activated_module(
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
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                result =
                    Some(dreamvm_etf::owned_to_etf(value).expect("project selected trace result"));
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("tpl_xmod_driver:{entry_name}/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("tpl_xmod_driver:{entry_name}/0 raised: {err:?}");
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

    let value = result.unwrap_or_else(|| panic!("tpl_xmod_driver:{entry_name}/0 never returned"));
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
    assert_atom(&mfa[0], "tpl_xmod_callee");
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
}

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
    assert_atom(&mfa[0], "tpl_xmod_callee");
    assert_atom(&mfa[1], "step");
    assert!(
        matches!(&mfa[2], Term::SmallInteger(1) | Term::Integer(1)),
        "step arity must be 1"
    );
    assert_atom(&elems[4], expected_tag);
}

/// `dbg:tpl(M,F,[])` on a function reached via a CROSS-MODULE TAIL call must
/// deliver the three `call` events OTP 29.0.5 delivers.
#[test]
fn tpl_xmod_tail_emits_call_events() {
    let msgs = run_entry("run");
    assert_eq!(
        msgs.len(),
        3,
        "expected 3 call events for 3 cross-module tail calls (OTP 29.0.5); got {msgs:?}"
    );
    assert_call(&msgs[0], 5);
    assert_call(&msgs[1], 0);
    assert_call(&msgs[2], -3);
}

/// `[{return_trace}]` on a function reached via a CROSS-MODULE TAIL call must
/// deliver the interleaved `call` + `return_from` sequence OTP 29.0.5 delivers.
#[test]
fn tpl_xmod_tail_return_trace_matches_otp_29() {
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
