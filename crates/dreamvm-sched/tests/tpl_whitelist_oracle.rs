//! `dbg:tpl` call-trace pattern WHITELIST oracle (observability O5).
//!
//! This oracle pins the divergence that broke the full `dbg:tpl` flow: DREAM
//! used to trace EVERY call once a process carried the `call` flag, even for
//! functions with no trace pattern installed. OTP treats call-trace patterns as
//! a strict whitelist -- a `{trace,_,call,_}` message is emitted only for a
//! function that carries a trace breakpoint (one installed by
//! `erlang:trace_pattern/3` / `trace:function/4`). A process with `call` set
//! but no pattern covering the called MFA traces NOTHING.
//!
//! ## Why this matters for `:dbg`
//!
//! `dbg:tpl(M,F,A)` runs `dbg:p(self(), call)` (arm the `call` flag) and only
//! later installs the pattern. Between those steps the `dbg` server calls dozens
//! of its OWN functions (`dbg:do_tp`, `dbg:req`, `dbg:ensure`, `lists:foreach`,
//! `rpc:call`, ...). Under the old trace-all behavior every one of those was
//! traced and flooded into the tracer, drowning the real `M:F/A` event and
//! corrupting the `:dbg` / `:recon` / `observer_cli` call-tracing surface. With
//! the whitelist fix only the patterned function fires.
//!
//! ## The differential (captured from OTP 29.0.5)
//!
//! `tpl_whitelist:run/0` enables `call` tracing on a worker but installs NO
//! trace pattern, then runs a workload making two local `step/1` calls. This is
//! the no-breakpoint window the `dbg` server hits between `dbg:p(self(), call)`
//! and `dbg:tpl`'s `do_tp` pattern install. OTP delivers ZERO messages:
//!
//! | # | message   |
//! | - | --------- |
//! |   | *(empty)* |
//!
//! Before the fix DREAM delivered a `call` message for every call (trace-all
//! when no pattern), which through the real `dbg` server flooded the tracer
//! with dbg's own internals and corrupted the `:dbg` / `:recon` /
//! `observer_cli` call-tracing surface.
//!
//! OTP source: `lib/runtime_tools/src/dbg.erl` (tpl/4 -> trace_pattern, p/2 ->
//! trace), `erts/emulator/beam/beam_bp.c` (erts_generic_breakpoint -- the
//! per-MFA breakpoint that gates call tracing), `erts/emulator/beam/erl_trace.c`
//! (erts_call_trace -- requires a breakpoint on the called function).

use std::sync::Arc;
use std::time::{Duration, Instant};

use dreamvm_atom_table::AtomTable;
use dreamvm_bif_erlang::BifTable;
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term;

/// Load `tpl_whitelist.beam`, run `run/0`, and return the collected
/// trace-message list (the entry's return value).
fn run_entry() -> Vec<Term> {
    let bytes = dreamvm_test_fixtures::fixture_bytes("tpl_whitelist");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let _ = dreamvm_bif_erlang::selected_stateless_bif_link_anchor();
    let _ = dreamvm_bif_lists::selected_stateless_bif_link_anchor();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let lists = dreamvm_test_fixtures::otp_fixture_bytes("lists")
        .expect("committed pinned OTP lists fixture");
    let lists = dreamvm_loader::parse_beam(lists).expect("parse pinned lists.beam");
    let lists = lower(&lists, &bif_table).expect("lower the tracer's lists reverse dependency");
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    for name in ["erlang", "erts_internal"] {
        let bytes = dreamvm_test_fixtures::otp_fixture_bytes(name)
            .expect("committed pinned trace dependency");
        let repr = dreamvm_loader::parse_beam(bytes).expect("parse pinned trace dependency");
        let dependency = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower pinned trace dependency");
        sched
            .activate_portable_module(Arc::new(dependency))
            .expect("activate exact trace dependency owner");
    }
    sched
        .activate_portable_module(Arc::new(lists))
        .expect("activate the tracer's pinned lists owner");
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("tpl whitelist fixture activates");

    let run_fn = sched.atom_table().intern("run").expect("intern entry");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut result: Option<dreamvm_term::OwnedTerm> = None;
    // Finish before the fixture's receive timeouts can return an empty list.
    let deadline = Instant::now() + Duration::from_secs(2);
    for _ in 0..1_000_000 {
        assert!(
            Instant::now() < deadline,
            "tpl_whitelist:run/0 exceeded its drive deadline"
        );
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                result = Some(value);
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("tpl_whitelist:run/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("tpl_whitelist:run/0 raised: {err:?}");
            }
            RunResult::Exited(_, SchedulerExitReason::Normal, _) => {}
            RunResult::Exited(pid, reason, _) => {
                panic!("tpl whitelist peer {pid:?} exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) => {
                if let dreamvm_interp::InterpError::OwnedUncaughtException(exception) = &err {
                    panic!(
                        "tpl whitelist peer {pid:?} raised {:?}, reason {:?}, stacktrace {:?}",
                        exception.class(),
                        dreamvm_etf::owned_to_etf(exception.reason().clone()),
                        dreamvm_etf::owned_to_etf(exception.stacktrace().clone()),
                    );
                }
                panic!("tpl whitelist peer {pid:?} raised: {err:?}");
            }
            RunResult::Drained => sched.park_for_io_public(1),
            _ => {}
        }
    }

    let value = result.unwrap_or_else(|| panic!("tpl_whitelist:run/0 never returned"));
    term_list_to_vec(&dreamvm_etf::owned_to_etf(value).expect("project actual trace list"))
}

fn term_list_to_vec(value: &Term) -> Vec<Term> {
    match value {
        Term::Nil => Vec::new(),
        Term::List { elements, tail } if matches!(tail.as_ref(), Term::Nil) => elements.clone(),
        other => panic!("expected a proper list, got {other:?}"),
    }
}

/// `dbg:p(W, call)` with NO `dbg:tpl` pattern installed must deliver ZERO
/// `call` trace messages: the `call` flag alone is not sufficient, a breakpoint
/// must be installed first (OTP 29.0.5 whitelist semantics). This is the
/// regression that broke the full `dbg:tpl` flow -- DREAM used to trace every
/// call in this no-pattern window, flooding the `:dbg` server's tracer with
/// dbg's own internals.
#[test]
fn tpl_call_flag_without_pattern_traces_nothing() {
    let msgs = run_entry();
    assert!(
        msgs.is_empty(),
        "the `call` flag with no trace pattern installed must trace nothing \
         (OTP 29.0.5 whitelist semantics); got {msgs:?}"
    );
}
