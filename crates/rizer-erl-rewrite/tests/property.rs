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
//   4. RenumberForBranches: BranchMap completeness -- map.entries.len() equals
//      the count of Clause branch sites in the module, as counted by an
//      independent walker that does not call the production renumber code.

use rizer_erl_ast::{Anno, BinOpKind, Clause, Expr, Form, Module, Qualifier};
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

// ---------------------------------------------------------------------------
// Property 4: BranchMap completeness invariant
//
// BranchMap.entries.len() must equal the number of Clause branch sites in the
// module, as counted by an independent walker that does NOT call any renumber
// production code.  The independent counter is the reference; the renumber
// pass is the implementation under test.
//
// "Clause branch site" means every clause list that RenumberForBranches
// records: Form::Function clauses, and Case/If/Receive/Try(of+catch)/
// LambdaFun/NamedFun/Maybe(else) clauses found anywhere in expression
// positions.  This mirrors the enumeration in renumber.rs exactly, but is
// written from first principles without calling walk.rs.
// ---------------------------------------------------------------------------

/// Count every Clause branch site in a Module without calling production code.
fn count_clause_branch_sites(module: &Module) -> usize {
    let mut n = 0;
    for form in &module.forms {
        if let Form::Function { clauses, .. } = form {
            // Each function clause is a branch site.
            n += clauses.len();
            for clause in clauses {
                n += count_clause_sites_in_exprs(&clause.body);
            }
        }
    }
    n
}

fn count_clause_sites_in_exprs(exprs: &[Expr]) -> usize {
    exprs.iter().map(count_clause_sites_in_expr).sum()
}

fn count_clause_sites_in_expr(expr: &Expr) -> usize {
    match expr {
        Expr::Case {
            subject, clauses, ..
        } => {
            // Each arm is a branch site; also recurse into subject and arm bodies.
            clauses.len()
                + count_clause_sites_in_expr(subject)
                + clauses
                    .iter()
                    .map(|c| count_clause_sites_in_exprs(&c.body))
                    .sum::<usize>()
        }
        Expr::If { clauses, .. } => {
            clauses.len()
                + clauses
                    .iter()
                    .map(|c| count_clause_sites_in_exprs(&c.body))
                    .sum::<usize>()
        }
        Expr::Receive {
            clauses,
            after_clause,
            ..
        } => {
            clauses.len()
                + clauses
                    .iter()
                    .map(|c| count_clause_sites_in_exprs(&c.body))
                    .sum::<usize>()
                + after_clause
                    .as_ref()
                    .map(|a| {
                        count_clause_sites_in_expr(&a.timeout)
                            + count_clause_sites_in_exprs(&a.body)
                    })
                    .unwrap_or(0)
        }
        Expr::Try {
            body,
            of_clauses,
            catch_clauses,
            after_body,
            ..
        } => {
            // of_clauses and catch_clauses are both branch sites.
            of_clauses.len()
                + catch_clauses.len()
                + count_clause_sites_in_exprs(body)
                + of_clauses
                    .iter()
                    .map(|c| count_clause_sites_in_exprs(&c.body))
                    .sum::<usize>()
                + catch_clauses
                    .iter()
                    .map(|c| count_clause_sites_in_exprs(&c.body))
                    .sum::<usize>()
                + count_clause_sites_in_exprs(after_body)
        }
        Expr::LambdaFun { clauses, .. } => {
            clauses.len()
                + clauses
                    .iter()
                    .map(|c| count_clause_sites_in_exprs(&c.body))
                    .sum::<usize>()
        }
        Expr::NamedFun { clauses, .. } => {
            clauses.len()
                + clauses
                    .iter()
                    .map(|c| count_clause_sites_in_exprs(&c.body))
                    .sum::<usize>()
        }
        Expr::Maybe {
            body, else_clauses, ..
        } => {
            else_clauses.len()
                + count_clause_sites_in_exprs(body)
                + else_clauses
                    .iter()
                    .map(|c| count_clause_sites_in_exprs(&c.body))
                    .sum::<usize>()
        }
        // Non-branch containers: recurse into sub-expressions.
        Expr::Match { pattern, expr, .. } => {
            count_clause_sites_in_expr(pattern) + count_clause_sites_in_expr(expr)
        }
        Expr::Tuple { elements, .. } => count_clause_sites_in_exprs(elements),
        Expr::Cons { head, tail, .. } => {
            count_clause_sites_in_expr(head) + count_clause_sites_in_expr(tail)
        }
        Expr::Map { entries, .. } => entries
            .iter()
            .map(|e| count_clause_sites_in_expr(&e.key) + count_clause_sites_in_expr(&e.value))
            .sum(),
        Expr::MapUpdate { base, entries, .. } => {
            count_clause_sites_in_expr(base)
                + entries
                    .iter()
                    .map(|e| {
                        count_clause_sites_in_expr(&e.key) + count_clause_sites_in_expr(&e.value)
                    })
                    .sum::<usize>()
        }
        Expr::Bin { elements, .. } => elements
            .iter()
            .map(|el| {
                count_clause_sites_in_expr(&el.value)
                    + el.size
                        .as_ref()
                        .map(|s| count_clause_sites_in_expr(s))
                        .unwrap_or(0)
            })
            .sum(),
        Expr::Record { base, fields, .. } => {
            base.as_ref()
                .map(|b| count_clause_sites_in_expr(b))
                .unwrap_or(0)
                + fields
                    .iter()
                    .map(|f| count_clause_sites_in_expr(&f.value))
                    .sum::<usize>()
        }
        Expr::RecordFieldAccess { base, .. } => count_clause_sites_in_expr(base),
        Expr::BinOp { left, right, .. } => {
            count_clause_sites_in_expr(left) + count_clause_sites_in_expr(right)
        }
        Expr::UnaryOp { operand, .. } => count_clause_sites_in_expr(operand),
        Expr::Call { callee, args, .. } => {
            count_clause_sites_in_expr(callee) + count_clause_sites_in_exprs(args)
        }
        Expr::Remote {
            module, function, ..
        } => count_clause_sites_in_expr(module) + count_clause_sites_in_expr(function),
        Expr::LocalFun {
            module,
            name,
            arity,
            ..
        } => {
            module
                .as_ref()
                .map(|m| count_clause_sites_in_expr(m))
                .unwrap_or(0)
                + count_clause_sites_in_expr(name)
                + count_clause_sites_in_expr(arity)
        }
        Expr::Catch { expr, .. } => count_clause_sites_in_expr(expr),
        Expr::Block { body, .. } => count_clause_sites_in_exprs(body),
        Expr::MaybeMatch { pattern, expr, .. } => {
            count_clause_sites_in_expr(pattern) + count_clause_sites_in_expr(expr)
        }
        Expr::Lc {
            elements,
            qualifiers,
            ..
        } => count_clause_sites_in_exprs(elements) + count_clause_sites_in_qualifiers(qualifiers),
        Expr::Bc {
            element,
            qualifiers,
            ..
        } => count_clause_sites_in_expr(element) + count_clause_sites_in_qualifiers(qualifiers),
        Expr::Mc {
            entries,
            qualifiers,
            ..
        } => {
            entries
                .iter()
                .map(|e| count_clause_sites_in_expr(&e.key) + count_clause_sites_in_expr(&e.value))
                .sum::<usize>()
                + count_clause_sites_in_qualifiers(qualifiers)
        }
        // Leaves: no sub-expressions.
        Expr::Atom { .. }
        | Expr::Integer { .. }
        | Expr::BigInteger { .. }
        | Expr::Float { .. }
        | Expr::Char { .. }
        | Expr::String { .. }
        | Expr::Var { .. }
        | Expr::Nil { .. }
        | Expr::RecordIndex { .. } => 0,
    }
}

fn count_clause_sites_in_qualifiers(qualifiers: &[Qualifier]) -> usize {
    qualifiers
        .iter()
        .map(|q| match q {
            Qualifier::Generate { pattern, expr, .. } => {
                count_clause_sites_in_expr(pattern) + count_clause_sites_in_expr(expr)
            }
            Qualifier::BinGenerate { pattern, expr, .. } => {
                count_clause_sites_in_expr(pattern) + count_clause_sites_in_expr(expr)
            }
            Qualifier::MapGenerate {
                key_pattern,
                value_pattern,
                expr,
                ..
            } => {
                count_clause_sites_in_expr(key_pattern)
                    + count_clause_sites_in_expr(value_pattern)
                    + count_clause_sites_in_expr(expr)
            }
            Qualifier::Zip { qualifiers, .. } => count_clause_sites_in_qualifiers(qualifiers),
            Qualifier::Filter { expr, .. } => count_clause_sites_in_expr(expr),
        })
        .sum()
}

/// Run the invariant assertion: map.entries.len() == independent clause count.
fn assert_branchmap_complete(module: Module) {
    let expected = count_clause_branch_sites(&module);
    let pass = RenumberForBranches {
        strategy: RenumberStrategy::Fresh { start_at: 0 },
    };
    let (_rewritten, map) = pass.run_and_map(module).unwrap();
    assert_eq!(
        map.entries.len(),
        expected,
        "BranchMap.entries.len() ({}) must equal the independent clause-site count ({})",
        map.entries.len(),
        expected,
    );
}

// --- Committed fixtures (parsed from .beam) ----------------------------------

static BOOL_OPS_BEAM: &[u8] = include_bytes!("fixtures/bool_ops.beam");
static CASE_IF_BEAM: &[u8] = include_bytes!("fixtures/case_if.beam");
static GUARDS_BEAM: &[u8] = include_bytes!("fixtures/guards.beam");
static COMPREHENSIONS_BEAM: &[u8] = include_bytes!("fixtures/comprehensions.beam");
static NESTED_BEAM: &[u8] = include_bytes!("fixtures/nested.beam");

fn load_module_for_property(beam: &[u8]) -> Module {
    use rizer_beam_format::{DebugInfo, ParsedBeam};
    use rizer_erl_ast::parse_forms;
    let parsed = ParsedBeam::parse(beam).expect("ParsedBeam::parse");
    let dbgi = parsed
        .dbgi()
        .expect("Dbgi chunk missing")
        .expect("Dbgi chunk decode");
    let abstract_code = match dbgi {
        DebugInfo::Erlang { abstract_code, .. } => abstract_code,
        other => panic!("unexpected Dbgi variant: {other:?}"),
    };
    parse_forms(abstract_code).expect("parse_forms")
}

#[test]
fn branchmap_complete_bool_ops() {
    // After DesugarBooleanOps the andalso/orelse become case clauses;
    // count on the desugared module to match what renumber sees.
    let module = load_module_for_property(BOOL_OPS_BEAM);
    let desugared = DesugarBooleanOps::default().run(module).unwrap();
    assert_branchmap_complete(desugared);
}

#[test]
fn branchmap_complete_case_if() {
    assert_branchmap_complete(load_module_for_property(CASE_IF_BEAM));
}

#[test]
fn branchmap_complete_guards() {
    assert_branchmap_complete(load_module_for_property(GUARDS_BEAM));
}

#[test]
fn branchmap_complete_comprehensions() {
    assert_branchmap_complete(load_module_for_property(COMPREHENSIONS_BEAM));
}

#[test]
fn branchmap_complete_nested() {
    let module = load_module_for_property(NESTED_BEAM);
    let desugared = DesugarBooleanOps::default().run(module).unwrap();
    assert_branchmap_complete(desugared);
}

// --- Hand-constructed shapes -------------------------------------------------

#[test]
fn branchmap_complete_flat_function_clauses() {
    // Two function clauses, no nested branches.
    let m = make_module(vec![
        make_clause(vec![atom_expr("a")], 1),
        make_clause(vec![atom_expr("b")], 2),
    ]);
    assert_branchmap_complete(m);
}

#[test]
fn branchmap_complete_case_in_body() {
    // Function clause containing a case with two arms.
    let subject = atom_expr("x");
    let case_expr = Expr::Case {
        subject: Box::new(subject),
        clauses: vec![
            make_clause(vec![atom_expr("a")], 10),
            make_clause(vec![atom_expr("_")], 11),
        ],
        anno: Anno::new(9),
    };
    let m = make_module(vec![make_clause(vec![case_expr], 1)]);
    // Expected: 1 function clause + 2 case arms = 3
    assert_branchmap_complete(m);
}

#[test]
fn branchmap_complete_deep_nesting_case_in_lambda_in_lc_filter() {
    // case in a lambda inside a list-comprehension filter.
    // Shape: f() -> [X || X <- Xs, (fun(V) -> case V of a -> true; _ -> false end end)(X)].
    //
    // Branch sites:
    //   - the function clause of f/0            = 1
    //   - the lambda clause (fun(V) -> ...)      = 1
    //   - the case arms (a -> true, _ -> false)  = 2
    // Total: 4
    let inner_case = Expr::Case {
        subject: Box::new(Expr::Var {
            name: "V".parse::<Atom>().unwrap(),
            anno: Anno::new(5),
        }),
        clauses: vec![
            make_clause(vec![atom_expr("a")], 5),
            make_clause(vec![atom_expr("_")], 6),
        ],
        anno: Anno::new(5),
    };
    let lambda = Expr::LambdaFun {
        clauses: vec![Clause {
            patterns: vec![Expr::Var {
                name: "V".parse::<Atom>().unwrap(),
                anno: Anno::new(4),
            }],
            guards: vec![],
            body: vec![inner_case],
            anno: Anno::new(4),
        }],
        anno: Anno::new(4),
    };
    let apply = Expr::Call {
        callee: Box::new(lambda),
        args: vec![Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(4),
        }],
        anno: Anno::new(4),
    };
    let lc = Expr::Lc {
        elements: vec![Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(3),
        }],
        qualifiers: vec![
            Qualifier::Generate {
                strict: false,
                pattern: Box::new(Expr::Var {
                    name: "X".parse::<Atom>().unwrap(),
                    anno: Anno::new(3),
                }),
                expr: Box::new(Expr::Var {
                    name: "Xs".parse::<Atom>().unwrap(),
                    anno: Anno::new(3),
                }),
                anno: Anno::new(3),
            },
            Qualifier::Filter {
                expr: Box::new(apply),
                anno: Anno::new(4),
            },
        ],
        anno: Anno::new(3),
    };
    let m = make_module(vec![make_clause(vec![lc], 1)]);
    // 1 (f/0 clause) + 1 (lambda clause) + 2 (case arms) = 4
    assert_branchmap_complete(m);
}
