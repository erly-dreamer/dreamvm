//! `erlang:trace_pattern/3` wildcard MATCH-COUNT differential oracle.
//!
//! A module-wildcard `trace_pattern({M,'_','_'}, true, Flags)` returns the
//! number of functions the breakpoint matched -- NOT a constant 1. OTP
//! enumerates the target module's code-info function table and applies the
//! breakpoint to each match (erts/emulator/beam/erl_bif_trace.c::
//! erts_bif_trace_pattern_helper -> erts_set_trace_pattern). The default
//! `global` scope counts only the exported subset; `[local]` and the
//! `[call_count]` breakpoint flag count ALL functions.
//!
//! DREAM previously stored the wildcard once and returned 1, so cprof's
//! per-module totals and `dbg:tpl(M, '_', '_')`'s reported count diverged. The
//! per-call breakpoint still fired at every covered call site; only the
//! `trace_pattern/3` RETURN value was wrong. This oracle pins the count.
//!
//! ## The differential (captured from OTP 29.0.1)
//!
//! `trace_pattern_count:run/0` installs each wildcard form on ITSELF and
//! returns the counts as a 7-tuple. The fixture has 3 exported functions
//! (`run/0`, `exp_a/1`, `exp_b/2`) plus the compiler-injected `module_info/0,1`
//! (5 exported) and 2 locals (`loc_x/0`, `loc_y/1`) for 7 total. C BEAM
//! (`erl -noshell -eval 'trace_pattern_count:run()'`) returns:
//!
//! ```text
//! {5, 7, 7, 1, 1, 0, 0}
//! ```
//!
//! | field         | spec                          | scope        | count |
//! | ------------- | ----------------------------- | ------------ | ----- |
//! | GlobalAll     | `{M,'_','_'}` `[]`            | exported     | 5     |
//! | LocalAll      | `{M,'_','_'}` `[local]`      | all          | 7     |
//! | CallCountAll  | `{M,'_','_'}` `[call_count]` | all          | 7     |
//! | FunWild       | `{M,exp_a,'_'}` `[]`         | exported     | 1     |
//! | ConcreteHit   | `{M,exp_a,1}` `[]`           | exported     | 1     |
//! | ConcreteMiss  | `{M,exp_a,9}` `[]`           | exported     | 0     |
//! | Unloaded      | `{nomod,'_','_'}` `[]`       | (not loaded) | 0     |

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

/// Load `trace_pattern_count.beam`, run `run/0`, and return the 7-tuple of
/// counts the fixture observed.
fn run_counts() -> Vec<Term> {
    let bytes = dreamvm_test_fixtures::fixture_bytes("trace_pattern_count");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let bif_table = BifTable::new();
    let module: DreamModule =
        lower(&repr, &TableLowerer(&atom_table), &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table);
    // register_module populates the export registry's exported + all-function
    // tables, which `trace_pattern/3` enumerates for its match count.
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
                panic!("trace_pattern_count:run/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => {
                panic!("trace_pattern_count:run/0 raised: {err:?}");
            }
            RunResult::Drained => break,
            _ => {}
        }
    }

    let value = result.unwrap_or_else(|| panic!("trace_pattern_count:run/0 never returned"));
    match value.view() {
        ReprView::Tuple(elems) => elems.to_vec(),
        other => panic!("run/0 must return a tuple of counts; got {other:?}"),
    }
}

fn int_at(counts: &[Term], idx: usize) -> i64 {
    match counts[idx].view() {
        ReprView::Int(n) => n,
        other => panic!("count field {idx} must be an integer; got {other:?}"),
    }
}

/// `trace_pattern/3` must return OTP's exact match count for each wildcard
/// form. On main this fails: every form returned 1 (`{1,1,1,1,1,1,1}`).
#[test]
fn trace_pattern_wildcard_returns_otp_match_count() {
    let counts = run_counts();
    assert_eq!(
        counts.len(),
        7,
        "run/0 must return a 7-tuple of counts; got {counts:?}"
    );

    // {GlobalAll, LocalAll, CallCountAll, FunWild, ConcreteHit, ConcreteMiss, Unloaded}
    let expected: [i64; 7] = [5, 7, 7, 1, 1, 0, 0];
    let got: Vec<i64> = (0..7).map(|i| int_at(&counts, i)).collect();
    assert_eq!(
        got, expected,
        "erlang:trace_pattern/3 wildcard match counts must equal the C BEAM \
         oracle (OTP 29.0.1):\n  \
         {{GlobalAll, LocalAll, CallCountAll, FunWild, ConcreteHit, ConcreteMiss, Unloaded}}\n  \
         expected {expected:?}\n  got      {got:?}\n\
         (global = 5 exported; local / call_count = 7 all; {{M,exp_a,'_'}} = 1; \
         {{M,exp_a,1}} = 1; {{M,exp_a,9}} = 0; unloaded module = 0)"
    );
}
