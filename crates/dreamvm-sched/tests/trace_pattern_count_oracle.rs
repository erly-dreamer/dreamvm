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
//! ## The differential (captured from OTP 29.0.5)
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
use dreamvm_ir::{DreamModule, lower};
use dreamvm_process::SpawnOpts;
use dreamvm_sched::{EntryPoint, RunResult, Scheduler, SchedulerExitReason};
use erly_etf::Term as EtfTerm;

/// Load `trace_pattern_count.beam`, run `run/0`, and return the 7-tuple of
/// counts the fixture observed.
fn run_counts() -> Vec<EtfTerm> {
    let bytes = dreamvm_test_fixtures::fixture_bytes("trace_pattern_count");
    let repr = dreamvm_loader::parse_beam(bytes).expect("parse beam");
    let atom_table = AtomTable::default();
    let mut bif_table = BifTable::new();
    bif_table.extend_process_bif_resolver();
    let module: DreamModule = lower(&repr, &bif_table).expect("lower module");
    let mut sched = Scheduler::new(atom_table, bif_table).expect("qualified test VM clock");
    for name in ["otp/erlang", "otp/erts_internal"] {
        let repr = dreamvm_loader::parse_beam(dreamvm_test_fixtures::fixture_bytes(name))
            .expect("parse pinned wrapper");
        let module = lower(&repr, sched.arc_environment().bifs.bif_table.as_ref())
            .expect("lower pinned wrapper");
        sched
            .activate_portable_module(Arc::new(module))
            .expect("activate exact wrapper owner");
    }
    // register_module populates the export registry's exported + all-function
    // tables, which `trace_pattern/3` enumerates for its match count.
    let module = sched
        .activate_portable_module(Arc::new(module))
        .expect("activate exact fixture owner");

    let run_fn = sched.atom_table().intern("run").expect("intern entry");
    let entry = sched.spawn_activated_module(
        module,
        EntryPoint {
            function: run_fn,
            args: vec![],
        },
        SpawnOpts::default(),
    );

    let mut result: Option<EtfTerm> = None;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    for _ in 0..1_000_000 {
        match sched.run_one() {
            RunResult::Exited(pid, SchedulerExitReason::Normal, value) if pid == entry => {
                result = Some(dreamvm_etf::owned_to_etf(value).expect("project owned counts"));
                break;
            }
            RunResult::Exited(pid, reason, _) if pid == entry => {
                panic!("trace_pattern_count:run/0 exited abnormally: {reason:?}");
            }
            RunResult::Exception(pid, err) if pid == entry => match err {
                dreamvm_interp::InterpError::OwnedUncaughtException(exception) => {
                    let (class, _, reason, stack) = exception.into_parts();
                    let stack = format!("{:?}", dreamvm_etf::owned_to_etf(stack));
                    panic!(
                        "trace_pattern_count:run/0 raised {class:?}: {:?}; stack={}",
                        dreamvm_etf::owned_to_etf(reason),
                        stack.chars().take(1200).collect::<String>()
                    );
                }
                other => panic!("trace_pattern_count:run/0 fault: {other:?}"),
            },
            // `trace_pattern/3` waits on the trace code barrier, so the
            // process is not runnable for a moment. `Drained` only says
            // nothing is runnable now; park and keep going until the deadline.
            RunResult::Drained => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "trace_pattern_count:run/0 never returned within 30s"
                );
                sched.park_for_io_public(1);
            }
            _ => {}
        }
    }

    let value = result.unwrap_or_else(|| panic!("trace_pattern_count:run/0 never returned"));
    match &value {
        EtfTerm::Tuple(tuple) => tuple.clone(),
        other => panic!("run/0 must return a tuple of counts; got {other:?}"),
    }
}

fn int_at(counts: &[EtfTerm], idx: usize) -> i64 {
    match &counts[idx] {
        EtfTerm::SmallInteger(n) => i64::from(*n),
        EtfTerm::Integer(n) => i64::from(*n),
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
         oracle (OTP 29.0.5):\n  \
         {{GlobalAll, LocalAll, CallCountAll, FunWild, ConcreteHit, ConcreteMiss, Unloaded}}\n  \
         expected {expected:?}\n  got      {got:?}\n\
         (global = 5 exported; local / call_count = 7 all; {{M,exp_a,'_'}} = 1; \
         {{M,exp_a,1}} = 1; {{M,exp_a,9}} = 0; unloaded module = 0)"
    );
}
