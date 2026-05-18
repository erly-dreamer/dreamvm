// Fixture-based tests: parse committed .beam files through the pass pipeline
// and assert structural properties.
//
// Fixture provenance:
//   crates/rizer-erl-rewrite/tests/fixtures/*.beam
//   Compiled with debug_info from the .erl source in the same directory
//   using the OTP 28.3 toolchain pinned in mise.toml.

use rizer_beam_format::{DebugInfo, ParsedBeam};
use rizer_erl_ast::{BinOpKind, Expr, Form, Module, parse_forms};
use rizer_erl_rewrite::{
    BranchMap, BumpArgsTemplate, BumpCall, DesugarBooleanOps, Instrument, InstrumentSite, Pass,
    RenumberForBranches, RenumberStrategy, Uninstrument,
};
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// Fixture loading helpers
// ---------------------------------------------------------------------------

static BOOL_OPS_BEAM: &[u8] = include_bytes!("fixtures/bool_ops.beam");
static CASE_IF_BEAM: &[u8] = include_bytes!("fixtures/case_if.beam");
static GUARDS_BEAM: &[u8] = include_bytes!("fixtures/guards.beam");
static COMPREHENSIONS_BEAM: &[u8] = include_bytes!("fixtures/comprehensions.beam");
static NESTED_BEAM: &[u8] = include_bytes!("fixtures/nested.beam");

fn load_module(beam: &[u8], name: &str) -> Module {
    let parsed = ParsedBeam::parse(beam)
        .unwrap_or_else(|e| panic!("ParsedBeam::parse failed on {name}: {e}"));
    let dbgi = parsed
        .dbgi()
        .unwrap_or_else(|| panic!("{name}.beam must have a Dbgi chunk"))
        .unwrap_or_else(|e| panic!("Dbgi chunk decode failed for {name}: {e}"));
    let abstract_code = match dbgi {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => panic!("{name}.beam unexpected Dbgi variant: {other:?}"),
    };
    parse_forms(abstract_code).unwrap_or_else(|e| panic!("parse_forms failed on {name}: {e}"))
}

/// Count BinOp(AndAlso|OrElse) nodes recursively.
fn count_bool_ops(module: &Module) -> usize {
    let mut n = 0;
    for form in &module.forms {
        if let Form::Function { clauses, .. } = form {
            for c in clauses {
                n += count_bool_ops_in_exprs(&c.body);
            }
        }
    }
    n
}

fn count_bool_ops_in_exprs(exprs: &[Expr]) -> usize {
    exprs.iter().map(count_bool_ops_in_expr).sum()
}

fn count_bool_ops_in_expr(e: &Expr) -> usize {
    match e {
        Expr::BinOp {
            op: BinOpKind::AndAlso | BinOpKind::OrElse,
            left,
            right,
            ..
        } => 1 + count_bool_ops_in_expr(left) + count_bool_ops_in_expr(right),
        Expr::BinOp { left, right, .. } => {
            count_bool_ops_in_expr(left) + count_bool_ops_in_expr(right)
        }
        Expr::Case {
            subject, clauses, ..
        } => {
            count_bool_ops_in_expr(subject)
                + clauses
                    .iter()
                    .flat_map(|c| c.body.iter())
                    .map(count_bool_ops_in_expr)
                    .sum::<usize>()
        }
        _ => 0,
    }
}

/// Count distinct synthetic line numbers in a BranchMap.
fn distinct_synthetic_lines(map: &BranchMap) -> usize {
    let mut seen: Vec<u32> = map.entries.iter().map(|e| e.synthetic_line).collect();
    seen.sort_unstable();
    seen.dedup();
    seen.len()
}

// ---------------------------------------------------------------------------
// bool_ops.beam tests
// ---------------------------------------------------------------------------

#[test]
fn bool_ops_has_bool_ops_before_desugar() {
    let module = load_module(BOOL_OPS_BEAM, "bool_ops");
    assert!(
        count_bool_ops(&module) > 0,
        "bool_ops.beam must contain AndAlso/OrElse before desugar"
    );
}

#[test]
fn bool_ops_no_bool_ops_after_desugar() {
    let module = load_module(BOOL_OPS_BEAM, "bool_ops");
    let result = DesugarBooleanOps::default().run(module).unwrap();
    assert_eq!(
        count_bool_ops(&result),
        0,
        "no AndAlso/OrElse must remain after DesugarBooleanOps"
    );
}

#[test]
fn bool_ops_desugar_idempotent() {
    let module = load_module(BOOL_OPS_BEAM, "bool_ops");
    let once = DesugarBooleanOps::default().run(module).unwrap();
    let twice = DesugarBooleanOps::default().run(once.clone()).unwrap();
    assert_eq!(
        once, twice,
        "DesugarBooleanOps must be idempotent on bool_ops"
    );
}

#[test]
fn bool_ops_round_trip_instrument_uninstrument() {
    let module = load_module(BOOL_OPS_BEAM, "bool_ops");
    let desugared = DesugarBooleanOps::default().run(module.clone()).unwrap();
    let instr = Instrument {
        bump_call: BumpCall {
            module: "rizer_cov".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::CounterAdd,
        },
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    let uninstr = Uninstrument {
        bump_call_module: "rizer_cov".parse::<Atom>().unwrap(),
        bump_call_function: "bump".parse::<Atom>().unwrap(),
    };
    let instrumented = instr.run(desugared.clone()).unwrap();
    let restored = uninstr.run(instrumented).unwrap();
    assert_eq!(
        desugared, restored,
        "round-trip must be lossless on bool_ops"
    );
}

// ---------------------------------------------------------------------------
// case_if.beam tests
// ---------------------------------------------------------------------------

#[test]
fn case_if_renumber_fresh_all_synthetic_distinct() {
    let module = load_module(CASE_IF_BEAM, "case_if");
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 0 },
    };
    let (_m, map) = pass.run_and_map(module).unwrap();
    let total = map.entries.len();
    let distinct = distinct_synthetic_lines(&map);
    assert_eq!(
        total, distinct,
        "all synthetic lines must be distinct in Fresh mode for case_if"
    );
    assert!(total > 0, "case_if must produce at least one branch entry");
}

#[test]
fn case_if_renumber_subline_encodes_original() {
    let module = load_module(CASE_IF_BEAM, "case_if");
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::SubLine { multiplier: 1000 },
    };
    let (_m, map) = pass.run_and_map(module).unwrap();
    for entry in &map.entries {
        assert!(
            entry.synthetic_line >= entry.original_line * 1000,
            "SubLine: synthetic must be >= original * multiplier"
        );
    }
}

// ---------------------------------------------------------------------------
// guards.beam tests
// ---------------------------------------------------------------------------

#[test]
fn guards_desugar_does_not_touch_guard_andalso() {
    // guards.erl has no andalso in the body -- all conditions are in guards.
    // After desugar, no andalso/orelse should have been converted in body
    // positions, and the module structure must remain the same as input.
    let module = load_module(GUARDS_BEAM, "guards");
    let before = count_bool_ops(&module);
    let after_m = DesugarBooleanOps::default().run(module).unwrap();
    let after = count_bool_ops(&after_m);
    // guards.erl has no andalso/orelse in body positions, so count unchanged.
    assert_eq!(
        before, after,
        "guards.erl has no body andalso/orelse; count must be unchanged by desugar"
    );
}

#[test]
fn guards_instrument_prepends_bump_to_each_clause() {
    let module = load_module(GUARDS_BEAM, "guards");
    let pass = Instrument {
        bump_call: BumpCall {
            module: "cov".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::CounterAdd,
        },
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    let result = pass.run(module).unwrap();
    for form in &result.forms {
        if let Form::Function { clauses, .. } = form {
            for clause in clauses {
                assert!(
                    !clause.body.is_empty(),
                    "every clause body must be non-empty after instrumentation"
                );
                // First expr must be the bump call.
                assert!(
                    is_remote_call(&clause.body[0], "cov", "bump"),
                    "first body expr must be cov:bump/N"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// comprehensions.beam tests
// ---------------------------------------------------------------------------

#[test]
fn comprehensions_desugar_succeeds() {
    let module = load_module(COMPREHENSIONS_BEAM, "comprehensions");
    // comprehensions.erl uses `>` and `=/=` operators, no andalso/orelse.
    let result = DesugarBooleanOps::default().run(module);
    assert!(
        result.is_ok(),
        "desugar must succeed on comprehensions.beam"
    );
    assert_eq!(count_bool_ops(&result.unwrap()), 0);
}

// ---------------------------------------------------------------------------
// nested.beam tests
// ---------------------------------------------------------------------------

#[test]
fn nested_full_pipeline() {
    // Run the canonical pipeline: desugar -> renumber -> instrument.
    let module = load_module(NESTED_BEAM, "nested");
    let desugared = DesugarBooleanOps::default().run(module).unwrap();
    let (renumbered, map) = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 1000 },
    }
    .run_and_map(desugared)
    .unwrap();
    let instrumented = Instrument {
        bump_call: BumpCall {
            module: "cov".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::CounterAdd,
        },
        sites: vec![InstrumentSite::EveryClauseBody],
    }
    .run(renumbered)
    .unwrap();

    assert!(
        !map.entries.is_empty(),
        "nested.erl must produce branch map entries"
    );
    assert_eq!(
        count_bool_ops(&instrumented),
        0,
        "no bool ops after full pipeline"
    );

    // Uninstrument round-trip after renumber (not back to original since
    // renumber mutated line numbers, but the desugar output is stable).
    let restored = Uninstrument {
        bump_call_module: "cov".parse::<Atom>().unwrap(),
        bump_call_function: "bump".parse::<Atom>().unwrap(),
    }
    .run(instrumented)
    .unwrap();
    // After uninstrument, no cov:bump calls remain.
    for form in &restored.forms {
        if let Form::Function { clauses, .. } = form {
            for clause in clauses {
                for expr in &clause.body {
                    assert!(
                        !is_remote_call(expr, "cov", "bump"),
                        "no cov:bump calls should remain after uninstrument"
                    );
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Helper
// ---------------------------------------------------------------------------

fn is_remote_call(expr: &Expr, m: &str, f: &str) -> bool {
    match expr {
        Expr::Call { callee, .. } => match callee.as_ref() {
            Expr::Remote {
                module, function, ..
            } => {
                matches!(module.as_ref(), Expr::Atom { value, .. } if value.as_str() == m)
                    && matches!(function.as_ref(), Expr::Atom { value, .. } if value.as_str() == f)
            }
            _ => false,
        },
        _ => false,
    }
}
