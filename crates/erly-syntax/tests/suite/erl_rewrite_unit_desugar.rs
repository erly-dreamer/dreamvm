// Unit tests for DesugarBooleanOps.
//
// Tests construct small Module values by hand, run the pass, and assert
// structural properties of the output. Every RewriteError variant that can
// be produced by this pass (none for the default config -- desugar is total)
// and the two-clause mode are exercised.

use erly_symbols::Atom;
use erly_syntax::erl_ast::{Anno, BinOpKind, Clause, Expr, Form, Module, Qualifier};
use erly_syntax::erl_rewrite::{DesugarBooleanOps, Pass};

// ---------------------------------------------------------------------------
// Helpers for anno introspection
// ---------------------------------------------------------------------------

fn expr_anno(e: &Expr) -> &Anno {
    e.anno()
}

/// Recursively collect every Anno from all sub-expressions inside `exprs`.
fn all_sub_expr_annos<'a>(exprs: &'a [Expr], out: &mut Vec<&'a Anno>) {
    for e in exprs {
        out.push(expr_anno(e));
        match e {
            Expr::Call { callee, args, .. } => {
                all_sub_expr_annos(std::slice::from_ref(callee.as_ref()), out);
                all_sub_expr_annos(args, out);
            }
            Expr::Remote {
                module, function, ..
            } => {
                all_sub_expr_annos(std::slice::from_ref(module.as_ref()), out);
                all_sub_expr_annos(std::slice::from_ref(function.as_ref()), out);
            }
            Expr::Tuple { elements, .. } => all_sub_expr_annos(elements, out),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Expr {
    Expr::Atom {
        value: s.parse::<Atom>().unwrap(),
        anno: Anno::new(1),
    }
}

fn var(s: &str) -> Expr {
    Expr::Var {
        name: s.parse::<Atom>().unwrap(),
        anno: Anno::new(1),
    }
}

fn binop(op: BinOpKind, left: Expr, right: Expr) -> Expr {
    Expr::BinOp {
        op,
        left: Box::new(left),
        right: Box::new(right),
        anno: Anno::new(1),
    }
}

fn simple_module(body: Vec<Expr>) -> Module {
    Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 0,
            clauses: vec![Clause {
                patterns: vec![],
                guards: vec![],
                body,
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    }
}

/// Extract body from the first function's first clause.
fn first_body(module: &Module) -> &[Expr] {
    match &module.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body,
        _ => panic!("expected Function form"),
    }
}

/// Count andalso/orelse BinOp nodes in the whole module (recursively).
fn count_bool_ops(exprs: &[Expr]) -> usize {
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
                    .map(|c| count_bool_ops(&c.body))
                    .sum::<usize>()
        }
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn andalso_rewrites_to_three_clause_case() {
    // `true andalso true` =>
    //   case true of
    //     true  -> true;
    //     false -> false;
    //     X     -> erlang:error({badarg, X})
    //   end
    let module = simple_module(vec![binop(BinOpKind::AndAlso, atom("true"), atom("true"))]);
    let result = DesugarBooleanOps::default().run(module).unwrap();
    let body = first_body(&result);
    assert_eq!(body.len(), 1);
    match &body[0] {
        Expr::Case { clauses, .. } => {
            assert_eq!(clauses.len(), 3, "expected 3 clauses: true, false, X");
            // Clause 1: pattern = true, body = [true]
            assert!(
                matches!(&clauses[0].patterns[0], Expr::Atom { value, .. } if value.as_str() == "true")
            );
            // Clause 2: pattern = false, body = [false]
            assert!(
                matches!(&clauses[1].patterns[0], Expr::Atom { value, .. } if value.as_str() == "false")
            );
            // Clause 3: pattern = Var, body = erlang:error(...)
            assert!(matches!(&clauses[2].patterns[0], Expr::Var { .. }));
            assert!(
                clauses[2].anno.generated,
                "badarg clause must have generated=true"
            );
        }
        other => panic!("expected Case, got {other:?}"),
    }
}

#[test]
fn orelse_rewrites_to_three_clause_case() {
    // `false orelse rhs` =>
    //   case false of
    //     true  -> true;
    //     false -> rhs;
    //     X     -> erlang:error({badarg, X})
    //   end
    // The right operand differs from both pattern atoms, so a false arm
    // that returned the left operand or the short-circuit atom cannot pass.
    let module = simple_module(vec![binop(BinOpKind::OrElse, atom("false"), atom("rhs"))]);
    let result = DesugarBooleanOps::default().run(module).unwrap();
    let body = first_body(&result);
    match &body[0] {
        Expr::Case { clauses, .. } => {
            assert_eq!(clauses.len(), 3);
            // Clause 1: pattern true -> body true (short-circuit value).
            assert!(
                matches!(&clauses[0].patterns[0], Expr::Atom { value, .. } if value.as_str() == "true")
            );
            assert!(
                matches!(&clauses[0].body[0], Expr::Atom { value, .. } if value.as_str() == "true")
            );
            // Clause 2: pattern false -> body rhs (the retained B operand).
            assert!(
                matches!(&clauses[1].patterns[0], Expr::Atom { value, .. } if value.as_str() == "false")
            );
            assert!(
                matches!(&clauses[1].body[0], Expr::Atom { value, .. } if value.as_str() == "rhs"),
                "the false arm keeps the right operand, not the left operand or \
                 the short-circuit atom"
            );
        }
        other => panic!("expected Case, got {other:?}"),
    }
}

#[test]
fn two_clause_mode_omits_badarg_arm() {
    let pass = DesugarBooleanOps {
        error_on_non_boolean: false,
    };
    let module = simple_module(vec![binop(BinOpKind::AndAlso, atom("true"), atom("true"))]);
    let result = pass.run(module).unwrap();
    let body = first_body(&result);
    match &body[0] {
        Expr::Case { clauses, .. } => {
            assert_eq!(clauses.len(), 2, "two-clause mode must omit badarg arm");
        }
        other => panic!("expected Case, got {other:?}"),
    }
}

#[test]
fn after_desugar_no_bool_ops_remain() {
    // A nested andalso/orelse expression should be fully desugared.
    let module = simple_module(vec![binop(
        BinOpKind::AndAlso,
        binop(BinOpKind::OrElse, atom("true"), atom("false")),
        atom("true"),
    )]);
    let result = DesugarBooleanOps::default().run(module).unwrap();
    let body = first_body(&result);
    assert_eq!(
        count_bool_ops(body),
        0,
        "no andalso/orelse should remain after desugar"
    );
}

#[test]
fn desugar_is_idempotent() {
    // Running the pass twice must produce the same result as running it once.
    let module = simple_module(vec![binop(BinOpKind::AndAlso, atom("true"), atom("true"))]);
    let once = DesugarBooleanOps::default().run(module.clone()).unwrap();
    let twice = DesugarBooleanOps::default().run(once.clone()).unwrap();
    // After the first run there are no AndAlso/OrElse nodes, so the second
    // run is a structural no-op (the output matches the first-run output).
    assert_eq!(once, twice, "DesugarBooleanOps must be idempotent");
}

#[test]
fn aux_var_avoids_collision() {
    // A module that already uses Cov1 should get Cov2 for the synthetic var.
    let module = Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 1,
            clauses: vec![Clause {
                patterns: vec![var("Cov1")],
                guards: vec![],
                body: vec![binop(BinOpKind::AndAlso, var("Cov1"), atom("true"))],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    };
    let result = DesugarBooleanOps::default().run(module).unwrap();
    let body = first_body(&result);
    match &body[0] {
        Expr::Case { clauses, .. } => {
            // The third clause's pattern IS the synthetic var (a catch-all
            // for the case subject); require it rather than skipping a
            // non-variable shape.
            let Expr::Var { name, .. } = &clauses[2].patterns[0] else {
                panic!(
                    "third clause pattern must be the synthetic var, got {:?}",
                    clauses[2].patterns[0]
                );
            };
            assert_ne!(
                name.as_str(),
                "Cov1",
                "synthetic var must not collide with existing Cov1"
            );
        }
        other => panic!("expected Case, got {other:?}"),
    }
}

#[test]
fn aux_var_avoids_named_fun_binder() {
    // A named fun self-referencing Cov1 must reserve that name: the
    // synthetic var becomes Cov2, otherwise the desugared switch's
    // subject would shadow the fun's self-reference.
    let named_fun = Expr::NamedFun {
        name: "Cov1".parse::<Atom>().unwrap(),
        clauses: vec![Clause {
            patterns: vec![],
            guards: vec![],
            body: vec![atom("ok")],
            anno: Anno::new(1),
        }],
        anno: Anno::new(1),
    };
    let module = simple_module(vec![binop(BinOpKind::AndAlso, named_fun, atom("true"))]);
    let result = DesugarBooleanOps::default().run(module).unwrap();
    let body = first_body(&result);
    match &body[0] {
        Expr::Case { clauses, .. } => {
            let Expr::Var { name, .. } = &clauses[2].patterns[0] else {
                panic!(
                    "third clause pattern must be the synthetic var, got {:?}",
                    clauses[2].patterns[0]
                );
            };
            assert_ne!(
                name.as_str(),
                "Cov1",
                "synthetic var must not collide with the named fun binder"
            );
        }
        other => panic!("expected Case, got {other:?}"),
    }
}

#[test]
fn guards_are_not_desugared() {
    // A module where andalso appears only inside a guard: must NOT be rewritten.
    // Guards: `when A andalso B` -- DesugarBooleanOps skips guard positions.
    let andalso_guard = Expr::BinOp {
        op: BinOpKind::AndAlso,
        left: Box::new(atom("true")),
        right: Box::new(atom("true")),
        anno: Anno::new(1),
    };
    let module = Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "g".parse::<Atom>().unwrap(),
            arity: 1,
            clauses: vec![Clause {
                patterns: vec![var("X")],
                guards: vec![vec![andalso_guard.clone()]],
                body: vec![atom("ok")],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    };
    let result = DesugarBooleanOps::default().run(module).unwrap();
    // The guard must still be the original expression, structurally equal.
    match &result.forms[0] {
        Form::Function { clauses, .. } => {
            assert_eq!(
                clauses[0].guards,
                vec![vec![andalso_guard.clone()]],
                "the guard sequence is preserved verbatim, not desugared"
            );
            assert!(
                matches!(
                    &clauses[0].guards[0][0],
                    Expr::BinOp {
                        op: BinOpKind::AndAlso,
                        ..
                    }
                ),
                "andalso in guard must not be desugared"
            );
        }
        _ => panic!("expected Function"),
    }
}

// ---------------------------------------------------------------------------
// generated=true belongs on the clause annotation
// ---------------------------------------------------------------------------

/// OTP's sys_coverage.erl:207 applies `erl_anno:set_generated(true, Anno)`
/// only to the CLAUSE annotation of the badarg arm, not to the body
/// sub-expressions inside it.
///
/// Pre-fix: `gen_anno` (with generated=true) is used for every node inside
/// the badarg clause body (the badarg atom, the Var, the Tuple, the erlang
/// atom, the error atom, the Remote, the Call, the Clause itself).
/// Post-fix: only the Clause's own anno carries generated=true; all
/// sub-expressions inside the clause body use a non-generated anno.
#[test]
fn badarg_clause_anno_generated_but_sub_exprs_not() {
    let module = simple_module(vec![binop(BinOpKind::AndAlso, atom("true"), atom("false"))]);
    let result = DesugarBooleanOps::default().run(module).unwrap();
    let body = first_body(&result);

    let case_clauses = match &body[0] {
        Expr::Case { clauses, .. } => clauses,
        other => panic!("expected Case, got {other:?}"),
    };

    // The badarg clause is the third (index 2).
    assert_eq!(case_clauses.len(), 3);
    let badarg_clause = &case_clauses[2];

    // The clause-level anno must be generated=true.
    assert!(
        badarg_clause.anno.generated,
        "badarg clause anno must have generated=true (sys_coverage.erl:207)"
    );

    // Every sub-expression node inside the clause body must NOT be generated.
    let mut sub_annos: Vec<&Anno> = Vec::new();
    all_sub_expr_annos(&badarg_clause.body, &mut sub_annos);
    // Also check the pattern (the Var node).
    all_sub_expr_annos(&badarg_clause.patterns, &mut sub_annos);

    for a in &sub_annos {
        assert!(
            !a.generated,
            "sub-expression nodes in the badarg clause body must have generated=false; \
             only the clause anno itself gets generated=true"
        );
    }
}

#[test]
fn filter_qualifier_andalso_not_desugared() {
    // `[X || X <- L, A andalso B]`: THIS filter is a guard test (bare
    // variables joined by `andalso`, as `erl_lint:is_guard_test/1` sees
    // it), so it must stay intact. Desugaring would turn the filter's
    // silent guard failure (the element is excluded from the list) into
    // a raised `badarg`, because the default rewrite ends its third case
    // arm in `erlang:error({badarg, X})`. A filter that is NOT a guard
    // test is desugared; see the guard-test-aware filter skip section
    // below.
    let filter_expr = binop(BinOpKind::AndAlso, var("A"), var("B"));
    let filter_expr_clone = filter_expr.clone();

    let module = Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "h".parse::<Atom>().unwrap(),
            arity: 1,
            clauses: vec![Clause {
                patterns: vec![var("L")],
                guards: vec![],
                body: vec![Expr::Lc {
                    elements: vec![var("X")],
                    qualifiers: vec![
                        Qualifier::Generate {
                            strict: false,
                            pattern: Box::new(var("X")),
                            expr: Box::new(var("L")),
                            anno: Anno::new(1),
                        },
                        Qualifier::Filter {
                            expr: Box::new(filter_expr),
                            anno: Anno::new(1),
                        },
                    ],
                    anno: Anno::new(1),
                }],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    };

    let result = DesugarBooleanOps::default().run(module).unwrap();

    // The filter qualifier's expression must still be the original andalso BinOp.
    match &result.forms[0] {
        Form::Function { clauses, .. } => {
            let body = &clauses[0].body;
            match &body[0] {
                Expr::Lc { qualifiers, .. } => {
                    let filter = qualifiers.iter().find_map(|q| {
                        if let Qualifier::Filter { expr, .. } = q {
                            Some(expr.as_ref())
                        } else {
                            None
                        }
                    });
                    let filter_expr = filter.expect("expected a Filter qualifier");
                    assert_eq!(
                        filter_expr, &filter_expr_clone,
                        "andalso inside comprehension filter must not be desugared"
                    );
                }
                other => panic!("expected Lc, got {other:?}"),
            }
        }
        _ => panic!("expected Function"),
    }
}

// ---------------------------------------------------------------------------
// Guard-test-aware filter skip
//
// OTP `sys_coverage.erl::expand_qualifiers` (lines 166-187) skips a filter
// only when `erl_lint:is_guard_test/1` returns true. A filter that is NOT a
// guard test (a local call, a record op, `f(X) andalso g(X)`, ...) is an
// ordinary body expression and its `andalso`/`orelse` ARE expanded.
// ---------------------------------------------------------------------------

/// `f(X)` -- a local (non-guard-BIF) call. Not a guard expression.
fn local_call(name: &str, arg: Expr) -> Expr {
    Expr::Call {
        callee: Box::new(atom(name)),
        args: vec![arg],
        anno: Anno::new(1),
    }
}

/// Build `g(L) -> [X || X <- L, <filter>].` and return its filter expression
/// after running `DesugarBooleanOps`.
fn desugar_filter(filter: Expr) -> Expr {
    let module = Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "g".parse::<Atom>().unwrap(),
            arity: 1,
            clauses: vec![Clause {
                patterns: vec![var("L")],
                guards: vec![],
                body: vec![Expr::Lc {
                    elements: vec![var("X")],
                    qualifiers: vec![
                        Qualifier::Generate {
                            strict: false,
                            pattern: Box::new(var("X")),
                            expr: Box::new(var("L")),
                            anno: Anno::new(1),
                        },
                        Qualifier::Filter {
                            expr: Box::new(filter),
                            anno: Anno::new(1),
                        },
                    ],
                    anno: Anno::new(1),
                }],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    };
    let result = DesugarBooleanOps::default().run(module).unwrap();
    match &result.forms[0] {
        Form::Function { clauses, .. } => match &clauses[0].body[0] {
            Expr::Lc { qualifiers, .. } => qualifiers
                .iter()
                .find_map(|q| match q {
                    Qualifier::Filter { expr, .. } => Some((**expr).clone()),
                    _ => None,
                })
                .expect("expected a Filter qualifier"),
            other => panic!("expected Lc, got {other:?}"),
        },
        _ => panic!("expected Function"),
    }
}

#[test]
fn non_guard_test_filter_andalso_is_desugared() {
    // `[X || X <- L, f(X) andalso g(X)]` -- the filter is NOT a guard test
    // (local calls are not guard BIFs), so it is an ordinary body expression
    // and its `andalso` must be expanded to a `case`.
    let filter = binop(
        BinOpKind::AndAlso,
        local_call("f", var("X")),
        local_call("g", var("X")),
    );
    let result = desugar_filter(filter);
    assert!(
        matches!(result, Expr::Case { .. }),
        "non-guard-test filter andalso must be desugared to a case, got {result:?}"
    );
    assert_eq!(
        count_bool_ops(std::slice::from_ref(&result)),
        0,
        "no andalso/orelse should remain in a desugared non-guard-test filter"
    );
}

#[test]
fn guard_test_filter_andalso_is_not_desugared() {
    // `[X || X <- L, is_integer(X) andalso is_atom(X)]` -- the filter IS a
    // guard test (type tests joined by andalso), so it must be left intact:
    // desugaring would turn a silent guard failure into a raised exception.
    let filter = binop(
        BinOpKind::AndAlso,
        local_call("is_integer", var("X")),
        local_call("is_atom", var("X")),
    );
    let expected = filter.clone();
    let result = desugar_filter(filter);
    assert_eq!(
        result, expected,
        "guard-test filter andalso must be left intact"
    );
}

#[test]
fn type_test_filter_is_not_touched() {
    // `[X || X <- L, is_integer(X)]` -- a bare type-test filter is a guard
    // test and contains no andalso/orelse; it must pass through unchanged.
    let filter = local_call("is_integer", var("X"));
    let expected = filter.clone();
    let result = desugar_filter(filter);
    assert_eq!(result, expected, "type-test filter must pass through");
}

// ---------------------------------------------------------------------------
// Generated case + sub-nodes carry the LEFT operand's annotation
// ---------------------------------------------------------------------------

/// OTP's bool_switch (sys_coverage.erl:198-210) sets `Anno = element(2, E)`
/// where `E` is the expanded LEFT operand, then uses that `Anno` for the case
/// node and every clause / sub-expression. The BinOp operator's own anno is
/// explicitly unused (`{op,_Anno,...}`). When the left operand and the
/// operator sit on different source lines, the generated nodes must point at
/// the left operand's line, not the operator's.
#[test]
fn generated_nodes_carry_left_operand_anno() {
    // Left operand on line 5, column 3; BinOp operator on line 9. The
    // column is non-default so an anno rebuilt from the line alone cannot
    // reproduce the generated nodes' annotations.
    let left = Expr::Atom {
        value: "true".parse::<Atom>().unwrap(),
        anno: Anno::new(5).with_column(3),
    };
    let right = Expr::Atom {
        value: "true".parse::<Atom>().unwrap(),
        anno: Anno::new(7),
    };
    let op = Expr::BinOp {
        op: BinOpKind::AndAlso,
        left: Box::new(left),
        right: Box::new(right),
        anno: Anno::new(9),
    };
    let module = simple_module(vec![op]);
    let result = DesugarBooleanOps::default().run(module).unwrap();
    let body = first_body(&result);
    // The pass copies the left operand's anno verbatim, so every generated
    // node except the badarg clause must equal the left anno exactly (line,
    // column, generated flag, and the remaining properties all carried
    // through or default).
    let left_anno = Anno::new(5).with_column(3);
    match &body[0] {
        Expr::Case { clauses, anno, .. } => {
            assert_eq!(
                anno, &left_anno,
                "case node carries the left operand's anno"
            );
            // Clause 1 (true) and clause 2 (false): annotations and pattern
            // annotations.
            assert_eq!(
                clauses[0].anno, left_anno,
                "true-clause anno is the left anno"
            );
            assert_eq!(
                clauses[0].patterns[0].anno(),
                &left_anno,
                "true-pattern anno is the left anno"
            );
            assert_eq!(
                clauses[1].anno, left_anno,
                "false-clause anno is the left anno"
            );
            assert_eq!(
                clauses[1].patterns[0].anno(),
                &left_anno,
                "false-pattern anno is the left anno"
            );
            // Clause 3 (badarg) anno: left anno + generated; its pattern var
            // keeps the left anno without generated.
            assert_eq!(
                clauses[2].anno,
                left_anno.clone().with_generated(true),
                "badarg-clause anno is the left anno plus generated"
            );
            assert_eq!(
                clauses[2].patterns[0].anno(),
                &left_anno,
                "badarg pattern var anno is the left anno without generated"
            );
            // Generated false-arm body atom.
            assert_eq!(
                expr_anno(&clauses[1].body[0]),
                &left_anno,
                "generated false atom carries the left anno"
            );
            // erlang:error call sub-nodes carry the left anno verbatim.
            let mut annos = Vec::new();
            all_sub_expr_annos(&clauses[2].body, &mut annos);
            for a in &annos {
                assert_eq!(
                    **a, left_anno,
                    "every generated badarg sub-node carries the left anno"
                );
            }
        }
        other => panic!("expected Case, got {other:?}"),
    }
}
