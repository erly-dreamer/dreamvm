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
//! ## The differential (captured from OTP 29.0.1)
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

/// Load `tpl_whitelist.beam`, run `run/0`, and return the collected
/// trace-message list (the entry's return value).
fn run_entry() -> Vec<Term> {
    let bytes = dreamvm_test_fixtures::fixture_bytes("tpl_whitelist");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table);
    sched.register_module(Arc::new(module.clone()));

    let run_fn = sched.atom_table().intern("run").expect("intern entry");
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
                panic!("tpl_whitelist:run/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("tpl_whitelist:run/0 raised: {err:?}");
            }
            RunResult::Drained => break,
            _ => {}
        }
    }

    let value = result.unwrap_or_else(|| panic!("tpl_whitelist:run/0 never returned"));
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

/// `dbg:p(W, call)` with NO `dbg:tpl` pattern installed must deliver ZERO
/// `call` trace messages: the `call` flag alone is not sufficient, a breakpoint
/// must be installed first (OTP 29.0.1 whitelist semantics). This is the
/// regression that broke the full `dbg:tpl` flow -- DREAM used to trace every
/// call in this no-pattern window, flooding the `:dbg` server's tracer with
/// dbg's own internals.
#[test]
fn tpl_call_flag_without_pattern_traces_nothing() {
    let msgs = run_entry();
    assert!(
        msgs.is_empty(),
        "the `call` flag with no trace pattern installed must trace nothing \
         (OTP 29.0.1 whitelist semantics); got {msgs:?}"
    );
}
