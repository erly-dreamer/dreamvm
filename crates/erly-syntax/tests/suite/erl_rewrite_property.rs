// Property-style tests: invariants over manually-generated inputs.
//
// No proptest framework -- plain #[test] asserting properties on a set
// of hand-crafted modules that cover the interesting shapes.
//
// Properties tested:
//   1. DesugarBooleanOps is idempotent.
//   2. Instrument then Uninstrument round-trips to the original module.
//   3. EveryBranch instruments branch arms nested in containers and inside
//      other branches' arm bodies (Move-A bug fix).

use erly_symbols::Atom;
use erly_syntax::erl_ast::{Anno, BinOpKind, Clause, Expr, Form, Module};
use erly_syntax::erl_rewrite::{
    BumpArgsTemplate, BumpCall, DesugarBooleanOps, Instrument, InstrumentSite, Pass, Uninstrument,
};

// ---------------------------------------------------------------------------
// Module builders
// ---------------------------------------------------------------------------

fn atom_expr(s: &str) -> Expr {
    Expr::Atom {
        value: s.parse::<Atom>().unwrap(),
        anno: Anno::new(1),
    }
}

fn binop(op: BinOpKind, l: Expr, r: Expr) -> Expr {
    Expr::BinOp {
        op,
        left: Box::new(l),
        right: Box::new(r),
        anno: Anno::new(1),
    }
}

fn make_clause(body: Vec<Expr>, line: u32) -> Clause {
    Clause {
        patterns: vec![],
        guards: vec![],
        body,
        anno: Anno::new(line),
    }
}

fn make_module(clauses: Vec<Clause>) -> Module {
    Module {
        name: "prop_test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 0,
            clauses,
            anno: Anno::new(1),
        }],
    }
}

/// Collect all BinOpKind::AndAlso/OrElse nodes in an expr tree.
fn count_bool_ops_in_module(m: &Module) -> usize {
    let mut count = 0;
    for form in &m.forms {
        if let Form::Function { clauses, .. } = form {
            for c in clauses {
                count += count_bool_ops_in_exprs(&c.body);
            }
        }
    }
    count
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

// ---------------------------------------------------------------------------
// Property 1: DesugarBooleanOps is idempotent
// ---------------------------------------------------------------------------

fn desugar_idempotency(module: Module) {
    let once = DesugarBooleanOps::default().run(module).unwrap();
    let twice = DesugarBooleanOps::default().run(once.clone()).unwrap();
    assert_eq!(
        once, twice,
        "DesugarBooleanOps must be idempotent on any module"
    );
    assert_eq!(
        count_bool_ops_in_module(&twice),
        0,
        "no bool ops should remain after desugar"
    );
}

#[test]
fn desugar_idempotent_no_bool_ops() {
    let module = make_module(vec![make_clause(vec![atom_expr("ok")], 1)]);
    desugar_idempotency(module);
}

#[test]
fn desugar_idempotent_single_andalso() {
    let m = make_module(vec![make_clause(
        vec![binop(
            BinOpKind::AndAlso,
            atom_expr("true"),
            atom_expr("true"),
        )],
        1,
    )]);
    desugar_idempotency(m);
}

#[test]
fn desugar_idempotent_single_orelse() {
    let m = make_module(vec![make_clause(
        vec![binop(
            BinOpKind::OrElse,
            atom_expr("false"),
            atom_expr("true"),
        )],
        1,
    )]);
    desugar_idempotency(m);
}

#[test]
fn desugar_idempotent_nested() {
    let inner = binop(BinOpKind::OrElse, atom_expr("true"), atom_expr("false"));
    let outer = binop(BinOpKind::AndAlso, inner, atom_expr("true"));
    let m = make_module(vec![make_clause(vec![outer], 1)]);
    desugar_idempotency(m);
}

#[test]
fn desugar_idempotent_multiple_clauses() {
    let m = make_module(vec![
        make_clause(
            vec![binop(
                BinOpKind::AndAlso,
                atom_expr("true"),
                atom_expr("ok"),
            )],
            1,
        ),
        make_clause(
            vec![binop(
                BinOpKind::OrElse,
                atom_expr("false"),
                atom_expr("yes"),
            )],
            2,
        ),
    ]);
    desugar_idempotency(m);
}

// ---------------------------------------------------------------------------
// Property 2: Instrument then Uninstrument round-trips
// ---------------------------------------------------------------------------

fn round_trip(module: Module) {
    let bump_module: Atom = "cov".parse().unwrap();
    let bump_func: Atom = "tick".parse().unwrap();
    let instr = Instrument {
        bump_call: BumpCall {
            module: bump_module.clone(),
            function: bump_func.clone(),
            args_template: BumpArgsTemplate::CounterAdd,
        },
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    let uninstr = Uninstrument {
        bump_call_module: bump_module,
        bump_call_function: bump_func,
    };
    let instrumented = instr.run(module.clone()).unwrap();
    let restored = uninstr.run(instrumented).unwrap();
    assert_eq!(
        module, restored,
        "Uninstrument(Instrument(m)) must equal original"
    );
}

#[test]
fn round_trip_single_clause() {
    round_trip(make_module(vec![make_clause(vec![atom_expr("ok")], 1)]));
}

#[test]
fn round_trip_two_clauses() {
    round_trip(make_module(vec![
        make_clause(vec![atom_expr("a")], 1),
        make_clause(vec![atom_expr("b")], 2),
    ]));
}

#[test]
fn round_trip_module_with_no_functions() {
    let module = Module {
        name: "empty".parse::<Atom>().unwrap(),
        forms: vec![],
    };
    round_trip(module);
}

// ---------------------------------------------------------------------------
// Property 3: EveryBranch instruments nested branches (Move-A bug fix)
//
// The old hand-rolled EveryBranch walk only descended into Block and Call, so
// a branch nested in a tuple, a Match RHS, or another branch's arm body was
// silently skipped -- undercounting branch coverage. The walk now rides the
// canonical exhaustive walker, so every branch arm anywhere in the body is
// instrumented. These tests assert exact site counts for shapes the old walk
// missed.
// ---------------------------------------------------------------------------

fn case_expr(line: u32, arm_lines: &[u32]) -> Expr {
    let clauses = arm_lines
        .iter()
        .map(|&l| Clause {
            patterns: vec![atom_expr("_")],
            guards: vec![],
            body: vec![atom_expr("ok")],
            anno: Anno::new(l),
        })
        .collect();
    Expr::Case {
        subject: Box::new(atom_expr("x")),
        clauses,
        anno: Anno::new(line),
    }
}

fn count_remote_calls(module: &Module, m: &str, f: &str) -> usize {
    fn in_exprs(exprs: &[Expr], m: &str, f: &str) -> usize {
        exprs.iter().map(|e| in_expr(e, m, f)).sum()
    }
    fn in_clauses(clauses: &[Clause], m: &str, f: &str) -> usize {
        clauses.iter().map(|c| in_exprs(&c.body, m, f)).sum()
    }
    fn is_call(e: &Expr, m: &str, f: &str) -> bool {
        match e {
            Expr::Call { callee, .. } => matches!(callee.as_ref(),
                Expr::Remote { module, function, .. }
                    if matches!(module.as_ref(), Expr::Atom { value, .. } if value.as_str() == m)
                        && matches!(function.as_ref(), Expr::Atom { value, .. } if value.as_str() == f)),
            _ => false,
        }
    }
    fn in_expr(e: &Expr, m: &str, f: &str) -> usize {
        let here = usize::from(is_call(e, m, f));
        let children = match e {
            Expr::Case {
                subject, clauses, ..
            } => in_expr(subject, m, f) + in_clauses(clauses, m, f),
            Expr::If { clauses, .. } => in_clauses(clauses, m, f),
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
            Expr::Tuple { elements, .. } => in_exprs(elements, m, f),
            Expr::Match { expr, .. } => in_expr(expr, m, f),
            Expr::Block { body, .. } => in_exprs(body, m, f),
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

fn every_branch_instrument(module: Module) -> Module {
    Instrument {
        bump_call: BumpCall {
            module: "cov".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::CounterAdd,
        },
        sites: vec![InstrumentSite::EveryBranch],
    }
    .run(module)
    .unwrap()
}

#[test]
fn every_branch_instruments_case_inside_tuple() {
    // f() -> {a, case x of _ -> ok end}.
    // The old walk only descended Block/Call, so a branch inside a tuple was
    // skipped. Expect 1 bump (the single case arm).
    let inner = case_expr(10, &[11]);
    let tuple = Expr::Tuple {
        elements: vec![atom_expr("a"), inner],
        anno: Anno::new(10),
    };
    let m = make_module(vec![make_clause(vec![tuple], 1)]);
    let instrumented = every_branch_instrument(m);
    assert_eq!(
        count_remote_calls(&instrumented, "cov", "bump"),
        1,
        "branch nested in a tuple must be instrumented"
    );
}

#[test]
fn every_branch_instruments_case_in_match_rhs() {
    // f() -> Y = case x of _ -> ok end, Y.
    let inner = case_expr(10, &[11]);
    let match_expr = Expr::Match {
        pattern: Box::new(Expr::Var {
            name: "Y".parse::<Atom>().unwrap(),
            anno: Anno::new(10),
        }),
        expr: Box::new(inner),
        anno: Anno::new(10),
    };
    let m = make_module(vec![make_clause(vec![match_expr], 1)]);
    let instrumented = every_branch_instrument(m);
    assert_eq!(
        count_remote_calls(&instrumented, "cov", "bump"),
        1,
        "branch on a Match RHS must be instrumented"
    );
}

#[test]
fn every_branch_instruments_case_nested_in_arm_body() {
    // f() -> case x of
    //          _ -> case y of _ -> ok end   % inner case in the outer arm body
    //        end.
    // Old walk kept arm bodies verbatim -> inner branch skipped.
    // Expect 2 bumps: outer arm (1) + inner arm (1).
    let inner = case_expr(20, &[21]);
    let outer = Expr::Case {
        subject: Box::new(atom_expr("x")),
        clauses: vec![Clause {
            patterns: vec![atom_expr("_")],
            guards: vec![],
            body: vec![inner],
            anno: Anno::new(11),
        }],
        anno: Anno::new(10),
    };
    let m = make_module(vec![make_clause(vec![outer], 1)]);
    let instrumented = every_branch_instrument(m);
    assert_eq!(
        count_remote_calls(&instrumented, "cov", "bump"),
        2,
        "branch nested inside another branch's arm body must be instrumented"
    );
}

#[test]
fn every_branch_does_not_bump_function_head() {
    // EveryBranch instruments branch arms, not function-clause heads.
    // f() -> ok.  (no branches) -> 0 bumps.
    let m = make_module(vec![make_clause(vec![atom_expr("ok")], 1)]);
    let instrumented = every_branch_instrument(m);
    assert_eq!(
        count_remote_calls(&instrumented, "cov", "bump"),
        0,
        "EveryBranch must not bump a branchless function-clause head"
    );
}
