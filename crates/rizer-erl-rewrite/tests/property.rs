// Property-style tests: invariants over manually-generated inputs.
//
// No proptest framework -- plain #[test] asserting properties on a set
// of hand-crafted modules that cover the interesting shapes.
//
// Properties tested:
//   1. DesugarBooleanOps is idempotent.
//   2. Instrument then Uninstrument round-trips to the original module.
//   3. RenumberForBranches: BranchEntry.original_line matches the pre-
//      renumber clause anno.line.

use rizer_erl_ast::{Anno, BinOpKind, Clause, Expr, Form, Module};
use rizer_erl_rewrite::{
    BumpArgsTemplate, BumpCall, DesugarBooleanOps, Instrument, InstrumentSite, Pass,
    RenumberForBranches, RenumberStrategy, Uninstrument,
};
use rizer_symbols::Atom;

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

fn collect_original_clause_lines(m: &Module) -> Vec<u32> {
    let mut lines = vec![];
    for form in &m.forms {
        if let Form::Function { clauses, .. } = form {
            for c in clauses {
                lines.push(c.anno.line);
            }
        }
    }
    lines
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
// Property 3: RenumberForBranches preserves original_line in BranchEntry
// ---------------------------------------------------------------------------

fn renumber_preserves_originals(module: Module) {
    let original_lines = collect_original_clause_lines(&module);
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 10000 },
    };
    let (_rewritten, map) = pass.run_and_map(module).unwrap();

    // Every pre-renumber clause line must appear as at least one entry's
    // original_line in the map.
    for line in &original_lines {
        assert!(
            map.entries.iter().any(|e| e.original_line == *line),
            "original_line {line} must appear in BranchMap"
        );
    }

    // All synthetic lines must be >= start_at.
    for entry in &map.entries {
        assert!(
            entry.synthetic_line >= 10000,
            "synthetic_line {} must be >= 10000",
            entry.synthetic_line
        );
    }
}

#[test]
fn renumber_preserves_originals_single_clause() {
    renumber_preserves_originals(make_module(vec![make_clause(vec![atom_expr("ok")], 7)]));
}

#[test]
fn renumber_preserves_originals_multi_clause() {
    renumber_preserves_originals(make_module(vec![
        make_clause(vec![atom_expr("a")], 3),
        make_clause(vec![atom_expr("b")], 9),
        make_clause(vec![atom_expr("c")], 15),
    ]));
}

#[test]
fn renumber_all_synthetic_lines_distinct_fresh() {
    let module = make_module(vec![
        make_clause(vec![atom_expr("a")], 1),
        make_clause(vec![atom_expr("b")], 2),
        make_clause(vec![atom_expr("c")], 3),
    ]);
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 0 },
    };
    let (_m, map) = pass.run_and_map(module).unwrap();
    let synths: Vec<u32> = map.entries.iter().map(|e| e.synthetic_line).collect();
    let mut deduped = synths.clone();
    deduped.sort_unstable();
    deduped.dedup();
    assert_eq!(
        synths.len(),
        deduped.len(),
        "all synthetic lines must be distinct in Fresh mode"
    );
}
