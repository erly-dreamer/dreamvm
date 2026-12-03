// Fixture-based tests: parse committed .beam files through the pass pipeline
// and assert structural properties.
//
// Fixture provenance:
//   crates/erly-erl-rewrite/tests/fixtures/*.beam
//   Compiled with debug_info from the .erl source in the same directory
//   using the OTP 28.3 toolchain pinned in mise.toml.

use erly_beam::{DebugInfo, ParsedBeam};
use erly_symbols::Atom;
use erly_syntax::erl_ast::{BinOpKind, Expr, Form, Module, parse_forms};
use erly_syntax::erl_rewrite::{
    BumpArgsTemplate, BumpCall, DesugarBooleanOps, Instrument, InstrumentSite, Pass, Uninstrument,
};

// ---------------------------------------------------------------------------
// Fixture loading helpers
// ---------------------------------------------------------------------------

static BOOL_OPS_BEAM: &[u8] = include_bytes!("../fixtures/bool_ops.beam");
static CASE_IF_BEAM: &[u8] = include_bytes!("../fixtures/case_if.beam");
static GUARDS_BEAM: &[u8] = include_bytes!("../fixtures/guards.beam");
static COMPREHENSIONS_BEAM: &[u8] = include_bytes!("../fixtures/comprehensions.beam");
static NESTED_BEAM: &[u8] = include_bytes!("../fixtures/nested.beam");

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
        // nested.erl wraps an `andalso` in an `if`; without this arm a
        // zero-count check would not establish its removal.
        Expr::If { clauses, .. } => clauses
            .iter()
            .flat_map(|c| c.body.iter())
            .map(count_bool_ops_in_expr)
            .sum::<usize>(),
        _ => 0,
    }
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
            module: "erly_cov".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::CounterAdd,
        },
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    let uninstr = Uninstrument {
        bump_call_module: "erly_cov".parse::<Atom>().unwrap(),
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
fn case_if_every_branch_instruments_nested_branches() {
    // EveryBranch instruments the arms of every branch node. case_if.erl has
    // two standalone branch nodes -- a `case` in `classify/1` and an `if` in
    // `signum/1` -- and every arm of both must receive a bump. (The
    // nested-branch path is exercised precisely in tests/property.rs.)
    let module = load_module(CASE_IF_BEAM, "case_if");
    let pass = Instrument {
        bump_call: BumpCall {
            module: "cov".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::CounterAdd,
        },
        sites: vec![InstrumentSite::EveryBranch],
    };
    let result = pass.run(module).unwrap();
    // Every arm contributes exactly one leading bump: classify/1's case
    // has three arms and signum/1's if has three, so the fixture total is
    // six, and each arm's first statement must BE the bump, so neither
    // a missed arm nor a doubled bump can pass.
    let bumps = count_remote_calls(&result, "cov", "bump");
    assert_eq!(
        bumps, 6,
        "EveryBranch must instrument each of the fixture's six arms"
    );
    let (placed, families) = count_leading_arm_bumps(&result, "cov", "bump");
    assert_eq!(families, 2, "two branch nodes in the fixture");
    assert_eq!(placed, 6, "every branch arm must lead with the bump call");
}

/// Count branch-node arm families whose every arm leads with `m:f(...)`,
/// and the total number of arms so led.
fn count_leading_arm_bumps(module: &Module, m: &str, f: &str) -> (usize, usize) {
    fn in_exprs(exprs: &[Expr], m: &str, f: &str, placed: &mut usize, families: &mut usize) {
        for e in exprs {
            in_expr(e, m, f, placed, families);
        }
    }
    fn in_clauses(
        clauses: &[erly_syntax::erl_ast::Clause],
        m: &str,
        f: &str,
        placed: &mut usize,
        families: &mut usize,
    ) {
        for c in clauses {
            in_exprs(&c.body, m, f, placed, families);
        }
    }
    fn in_expr(e: &Expr, m: &str, f: &str, placed: &mut usize, families: &mut usize) {
        match e {
            Expr::Case {
                subject, clauses, ..
            } => {
                in_expr(subject, m, f, placed, families);
                *families += 1;
                *placed += clauses
                    .iter()
                    .filter(|c| c.body.len() >= 2 && is_remote_call(&c.body[0], m, f))
                    .count();
                in_clauses(clauses, m, f, placed, families);
            }
            Expr::If { clauses, .. } => {
                *families += 1;
                *placed += clauses
                    .iter()
                    .filter(|c| c.body.len() >= 2 && is_remote_call(&c.body[0], m, f))
                    .count();
                in_clauses(clauses, m, f, placed, families);
            }
            Expr::Receive {
                clauses,
                after_clause,
                ..
            } => {
                in_clauses(clauses, m, f, placed, families);
                if let Some(a) = after_clause {
                    in_exprs(&a.body, m, f, placed, families);
                }
            }
            Expr::Try {
                body,
                of_clauses,
                catch_clauses,
                after_body,
                ..
            } => {
                in_exprs(body, m, f, placed, families);
                in_clauses(of_clauses, m, f, placed, families);
                in_clauses(catch_clauses, m, f, placed, families);
                in_exprs(after_body, m, f, placed, families);
            }
            Expr::LambdaFun { clauses, .. } | Expr::NamedFun { clauses, .. } => {
                in_clauses(clauses, m, f, placed, families);
            }
            Expr::Block { body, .. } => in_exprs(body, m, f, placed, families),
            Expr::Tuple { elements, .. } => in_exprs(elements, m, f, placed, families),
            Expr::Match { expr, .. } => in_expr(expr, m, f, placed, families),
            Expr::Call { callee, args, .. } => {
                in_expr(callee, m, f, placed, families);
                in_exprs(args, m, f, placed, families);
            }
            _ => {}
        }
    }
    let mut placed = 0;
    let mut families = 0;
    for form in &module.forms {
        if let Form::Function { clauses, .. } = form {
            in_clauses(clauses, m, f, &mut placed, &mut families);
        }
    }
    (placed, families)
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
    let after_m = DesugarBooleanOps::default().run(module.clone()).unwrap();
    // guards.erl keeps every condition in its guard sequences; a body-only
    // counter cannot see them, so compare the whole module (guards
    // included) and require desugar to be a structural no-op.
    assert_eq!(
        after_m, module,
        "desugar must not touch guards.erl's guard sequences or bodies"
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
    // Run the canonical pipeline: desugar -> instrument.
    let module = load_module(NESTED_BEAM, "nested");
    let desugared = DesugarBooleanOps::default().run(module).unwrap();
    let instrumented = Instrument {
        bump_call: BumpCall {
            module: "cov".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::CounterAdd,
        },
        sites: vec![InstrumentSite::EveryClauseBody],
    }
    .run(desugared.clone())
    .unwrap();

    assert_eq!(
        count_bool_ops(&instrumented),
        0,
        "no bool ops after full pipeline"
    );

    // Uninstrument round-trip: instrument then uninstrument restores the
    // desugared module exactly. A top-level body-only absence check would
    // miss bumps surviving in nested positions or other structural changes.
    let restored = Uninstrument {
        bump_call_module: "cov".parse::<Atom>().unwrap(),
        bump_call_function: "bump".parse::<Atom>().unwrap(),
    }
    .run(instrumented)
    .unwrap();
    assert_eq!(
        restored, desugared,
        "uninstrument must restore the pre-instrumented tree exactly"
    );
}

// ---------------------------------------------------------------------------
// Helper
// ---------------------------------------------------------------------------

/// Count `m:f(...)` remote-call sites anywhere in the module, walking every
/// function-clause and branch-arm body. Used to confirm `EveryBranch`
/// instruments nested branches.
fn count_remote_calls(module: &Module, m: &str, f: &str) -> usize {
    fn in_exprs(exprs: &[Expr], m: &str, f: &str) -> usize {
        exprs.iter().map(|e| in_expr(e, m, f)).sum()
    }
    fn in_clauses(clauses: &[erly_syntax::erl_ast::Clause], m: &str, f: &str) -> usize {
        clauses.iter().map(|c| in_exprs(&c.body, m, f)).sum()
    }
    fn in_expr(e: &Expr, m: &str, f: &str) -> usize {
        let here = usize::from(is_remote_call(e, m, f));
        let children = match e {
            Expr::Case {
                subject, clauses, ..
            } => in_expr(subject, m, f) + in_clauses(clauses, m, f),
            Expr::If { clauses, .. } => in_clauses(clauses, m, f),
            Expr::Receive {
                clauses,
                after_clause,
                ..
            } => {
                in_clauses(clauses, m, f)
                    + after_clause
                        .as_ref()
                        .map(|a| in_exprs(&a.body, m, f))
                        .unwrap_or(0)
            }
            Expr::Try {
                body,
                of_clauses,
                catch_clauses,
                after_body,
                ..
            } => {
                in_exprs(body, m, f)
                    + in_clauses(of_clauses, m, f)
                    + in_clauses(catch_clauses, m, f)
                    + in_exprs(after_body, m, f)
            }
            Expr::LambdaFun { clauses, .. } | Expr::NamedFun { clauses, .. } => {
                in_clauses(clauses, m, f)
            }
            Expr::Block { body, .. } => in_exprs(body, m, f),
            Expr::Tuple { elements, .. } => in_exprs(elements, m, f),
            Expr::Match { expr, .. } => in_expr(expr, m, f),
            Expr::Call { callee, args, .. } => in_expr(callee, m, f) + in_exprs(args, m, f),
            _ => 0,
        };
        here + children
    }
    module
        .forms
        .iter()
        .map(|form| match form {
            Form::Function { clauses, .. } => in_clauses(clauses, m, f),
            _ => 0,
        })
        .sum()
}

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
