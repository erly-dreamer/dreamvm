// Unit tests for the Instrument pass.

use std::sync::Arc;

use erly_symbols::{Atom, FunctionRef, ModuleRef};
use erly_syntax::erl_ast::{
    Anno, BinElement, Clause, Expr, Form, MapEntry, MapEntryKind, Module, Qualifier,
};
use erly_syntax::erl_rewrite::{
    BranchKind, BumpArgsTemplate, BumpCall, Instrument, InstrumentContext, InstrumentSite, Pass,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_expr(s: &str) -> Expr {
    Expr::Atom {
        value: s.parse::<Atom>().unwrap(),
        anno: Anno::new(1),
    }
}

fn two_clause_module() -> Module {
    // f(a) -> ok1;
    // f(_) -> ok2.
    Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 1,
            clauses: vec![
                Clause {
                    patterns: vec![atom_expr("a")],
                    guards: vec![],
                    body: vec![atom_expr("ok1")],
                    anno: Anno::new(5),
                },
                Clause {
                    patterns: vec![atom_expr("_")],
                    guards: vec![],
                    body: vec![atom_expr("ok2")],
                    anno: Anno::new(6),
                },
            ],
            anno: Anno::new(4),
        }],
    }
}

fn counter_bump_call() -> BumpCall {
    BumpCall {
        module: "counters".parse::<Atom>().unwrap(),
        function: "add".parse::<Atom>().unwrap(),
        args_template: BumpArgsTemplate::CounterAdd,
    }
}

fn noop_bump_call() -> BumpCall {
    // A bump that emits `erlang:'+'(0, 0)` -- no side effect, useful for
    // realfixture tests where we verify return-value equivalence.
    BumpCall {
        module: "erlang".parse::<Atom>().unwrap(),
        function: "+".parse::<Atom>().unwrap(),
        args_template: BumpArgsTemplate::Custom(Arc::new(|_ctx: &InstrumentContext| {
            vec![
                Expr::Integer {
                    value: 0,
                    anno: Anno::new(0),
                },
                Expr::Integer {
                    value: 0,
                    anno: Anno::new(0),
                },
            ]
        })),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn every_clause_body_prepends_bump_to_each_clause() {
    let pass = Instrument {
        bump_call: counter_bump_call(),
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    let result = pass.run(two_clause_module()).unwrap();
    match &result.forms[0] {
        Form::Function { clauses, .. } => {
            assert_eq!(clauses.len(), 2);
            for (clause, original_body) in clauses
                .iter()
                .zip([vec![atom_expr("ok1")], vec![atom_expr("ok2")]])
            {
                // First expr must be the bump call.
                assert!(
                    is_remote_call(&clause.body[0], "counters", "add"),
                    "first expr must be counters:add bump"
                );
                // The original body follows the bump, verbatim and in order.
                assert_eq!(
                    &clause.body[1..],
                    original_body.as_slice(),
                    "original body must follow the bump unchanged"
                );
            }
        }
        _ => panic!("expected Function"),
    }
}

#[test]
fn functions_site_instruments_only_matching_ref() {
    // Two functions: the listed f/1 and an unlisted g/0. Only f/1's clause
    // bodies may gain the bump.
    let mut module = two_clause_module();
    module.forms.push(Form::Function {
        name: "g".parse::<Atom>().unwrap(),
        arity: 0,
        clauses: vec![Clause {
            patterns: vec![],
            guards: vec![],
            body: vec![atom_expr("untouched")],
            anno: Anno::new(7),
        }],
        anno: Anno::new(7),
    });
    let func_ref = FunctionRef::new(
        ModuleRef::Erlang("test".parse::<Atom>().unwrap()),
        "f".parse::<Atom>().unwrap(),
        1,
    );
    let pass = Instrument {
        bump_call: counter_bump_call(),
        sites: vec![InstrumentSite::Functions {
            refs: vec![func_ref],
        }],
    };
    let result = pass.run(module).unwrap();
    match &result.forms[0] {
        Form::Function { clauses, .. } => {
            for clause in clauses {
                assert!(
                    is_remote_call(&clause.body[0], "counters", "add"),
                    "all clauses of the listed function should be instrumented"
                );
            }
        }
        _ => panic!("expected Function"),
    }
    match &result.forms[1] {
        Form::Function { name, clauses, .. } => {
            assert_eq!(name.as_str(), "g");
            assert_eq!(
                clauses[0].body,
                vec![atom_expr("untouched")],
                "a function outside the selection must stay unchanged"
            );
        }
        other => panic!("expected the second function, got {other:?}"),
    }
}

#[test]
fn custom_args_template_invoked() {
    // The template records how often it ran and emits a distinguishable
    // argument; the rewritten module must carry that argument in a
    // my_mod:bump/1 call at every instrumented site.
    let calls = Arc::new(std::sync::Mutex::new(0_u32));
    let calls_clone = Arc::clone(&calls);
    let pass = Instrument {
        bump_call: BumpCall {
            module: "my_mod".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::Custom(Arc::new(move |_ctx| {
                *calls_clone.lock().unwrap() += 1;
                vec![Expr::Integer {
                    value: 42,
                    anno: Anno::new(0),
                }]
            })),
        },
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    let result = pass.run(two_clause_module()).unwrap();
    assert_eq!(
        *calls.lock().unwrap(),
        2,
        "the Custom args builder runs once per instrumented site"
    );
    match &result.forms[0] {
        Form::Function { clauses, .. } => {
            for clause in clauses {
                assert!(
                    is_remote_call(&clause.body[0], "my_mod", "bump"),
                    "each site must call my_mod:bump"
                );
                let Expr::Call { args, .. } = &clause.body[0] else {
                    panic!("expected a call, got {:?}", clause.body[0]);
                };
                assert_eq!(
                    args.len(),
                    1,
                    "the bump call carries exactly the template's arguments"
                );
                assert!(
                    matches!(&args[0], Expr::Integer { value: 42, .. }),
                    "the emitted argument is the template's value, got {:?}",
                    args[0]
                );
            }
        }
        _ => panic!("expected Function"),
    }
}

/// Verify that `InstrumentContext::index` increases monotonically across sites
/// when `BumpArgsTemplate::Custom` is used.  The two-clause `f/1` module has
/// two clause-body sites; their indices must be 0 and 1.
#[test]
fn custom_closure_receives_increasing_site_indices() {
    let indices = Arc::new(std::sync::Mutex::new(Vec::<u32>::new()));
    let indices_clone = Arc::clone(&indices);
    let pass = Instrument {
        bump_call: BumpCall {
            module: "my_mod".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::Custom(Arc::new(move |ctx: &InstrumentContext| {
                indices_clone.lock().unwrap().push(ctx.index);
                vec![]
            })),
        },
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    pass.run(two_clause_module()).unwrap();
    let seen = indices.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![0, 1],
        "Custom closure must see monotonically increasing indices: {seen:?}"
    );
}

#[test]
fn bump_call_is_remote_call_shape() {
    let pass = Instrument {
        bump_call: noop_bump_call(),
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    let result = pass.run(two_clause_module()).unwrap();
    match &result.forms[0] {
        Form::Function { clauses, .. } => {
            for clause in clauses {
                assert!(
                    is_remote_call(&clause.body[0], "erlang", "+"),
                    "bump must be a remote call"
                );
            }
        }
        _ => panic!("expected Function"),
    }
}

#[test]
fn instrument_does_not_touch_guards() {
    // Guards must remain untouched after instrumentation.
    let module = Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "g".parse::<Atom>().unwrap(),
            arity: 1,
            clauses: vec![Clause {
                patterns: vec![atom_expr("x")],
                guards: vec![vec![atom_expr("true")]],
                body: vec![atom_expr("ok")],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    };
    let pass = Instrument {
        bump_call: counter_bump_call(),
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    let result = pass.run(module).unwrap();
    match &result.forms[0] {
        Form::Function { clauses, .. } => {
            // Guard unchanged: the full guard sequence is preserved verbatim.
            assert_eq!(
                clauses[0].guards,
                vec![vec![atom_expr("true")]],
                "guard sequence must not be modified"
            );
        }
        _ => panic!("expected Function"),
    }
}

// ---------------------------------------------------------------------------
// Helpers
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

/// Build a single-function module with `stmts` as body expressions and a
/// single function clause annotated at `clause_line`.
fn single_body_module(clause_line: u32, stmts: Vec<Expr>) -> Module {
    Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 0,
            clauses: vec![Clause {
                patterns: vec![],
                guards: vec![],
                body: stmts,
                anno: Anno::new(clause_line),
            }],
            anno: Anno::new(clause_line),
        }],
    }
}

fn expr_at(line: u32) -> Expr {
    Expr::Atom {
        value: "ok".parse::<Atom>().unwrap(),
        anno: Anno::new(line),
    }
}

type RecordedPairs = Arc<std::sync::Mutex<Vec<(u32, u32)>>>;

fn custom_recording_bump() -> (BumpCall, RecordedPairs) {
    let pairs: RecordedPairs = Arc::new(std::sync::Mutex::new(Vec::new()));
    let pairs_clone = Arc::clone(&pairs);
    let bump = BumpCall {
        module: "t".parse::<Atom>().unwrap(),
        function: "bump".parse::<Atom>().unwrap(),
        args_template: BumpArgsTemplate::Custom(Arc::new(move |ctx: &InstrumentContext| {
            pairs_clone.lock().unwrap().push((ctx.index, ctx.line));
            vec![]
        })),
    };
    (bump, pairs)
}

// ---------------------------------------------------------------------------
// EveryLine tests
// ---------------------------------------------------------------------------

/// A three-statement body on three distinct lines gets three bumps, each
/// immediately preceding its statement, in order with increasing index.
#[test]
fn every_line_distinct_lines_get_one_bump_each() {
    let stmts = vec![expr_at(10), expr_at(11), expr_at(12)];
    let module = single_body_module(10, stmts);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    let result = pass.run(module).unwrap();

    // The closure should have fired three times.
    let seen = pairs.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![(0, 10), (1, 11), (2, 12)],
        "three distinct lines -> three bumps with increasing index: {seen:?}"
    );

    // Structural check: body is [bump, stmt, bump, stmt, bump, stmt].
    let body = match &result.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body,
        _ => panic!("expected Function"),
    };
    assert_eq!(body.len(), 6, "three bumps + three stmts = 6");
    assert!(is_remote_call(&body[0], "t", "bump"));
    assert!(is_remote_call(&body[2], "t", "bump"));
    assert!(is_remote_call(&body[4], "t", "bump"));
}

/// Two statements on the same source line produce exactly ONE bump.
#[test]
fn every_line_dedup_same_line_gets_single_bump() {
    let stmts = vec![expr_at(5), expr_at(5)];
    let module = single_body_module(5, stmts);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    let result = pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![(0, 5)],
        "two stmts on same line -> one bump: {seen:?}"
    );

    // Structural: [bump, stmt, stmt] -- bump only before the first occurrence.
    let body = match &result.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body,
        _ => panic!("expected Function"),
    };
    assert_eq!(body.len(), 3, "one bump + two stmts = 3");
    assert!(is_remote_call(&body[0], "t", "bump"));
}

/// Nested `case` arms each get their own per-line bumps; the arm body lines
/// are independent from the outer body's seen-lines set.
#[test]
fn every_line_nested_case_arms_get_per_line_bumps() {
    // f() ->
    //   A,          % line 1
    //   case X of   % line 2
    //     a -> B;   % line 3  (arm 1 body, line 3)
    //     _ -> C    % line 4  (arm 2 body, line 4)
    //   end.
    let case_expr = Expr::Case {
        subject: Box::new(expr_at(2)),
        clauses: vec![
            Clause {
                patterns: vec![expr_at(3)],
                guards: vec![],
                body: vec![expr_at(3)],
                anno: Anno::new(3),
            },
            Clause {
                patterns: vec![expr_at(4)],
                guards: vec![],
                body: vec![expr_at(4)],
                anno: Anno::new(4),
            },
        ],
        anno: Anno::new(2),
    };
    let stmts = vec![expr_at(1), case_expr];
    let module = single_body_module(1, stmts);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    // Outer body: line 1 -> index 0; line 2 (case expr) -> index 1.
    // Arm 1 body: line 3 -> index 2.
    // Arm 2 body: line 4 -> index 3.
    assert_eq!(
        seen,
        vec![(0, 1), (1, 2), (2, 3), (3, 4)],
        "outer + two case arms: {seen:?}"
    );
}

/// `Custom` closure sees correct `(index, line)` for each line site.
#[test]
fn every_line_custom_closure_sees_correct_index_and_line() {
    let stmts = vec![expr_at(20), expr_at(21), expr_at(20)];
    let module = single_body_module(20, stmts);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    // Line 20 first, then 21; third stmt at line 20 is deduped.
    assert_eq!(
        seen,
        vec![(0, 20), (1, 21)],
        "custom closure index/line pairs: {seen:?}"
    );
}

/// Bump expressions emitted by `EveryLine` have the correct remote-call shape.
#[test]
fn every_line_bump_has_remote_call_shape() {
    let stmts = vec![expr_at(1)];
    let module = single_body_module(1, stmts);
    let pass = Instrument {
        bump_call: counter_bump_call(),
        sites: vec![InstrumentSite::EveryLine],
    };
    let result = pass.run(module).unwrap();
    let body = match &result.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body,
        _ => panic!("expected Function"),
    };
    assert!(
        is_remote_call(&body[0], "counters", "add"),
        "bump must be counters:add remote call"
    );
}

// ---------------------------------------------------------------------------
// CounterAdd looks up the counter with persistent_term:get
// ---------------------------------------------------------------------------

/// When a function parameter is named `Cref`, the `CounterAdd` bump must NOT
/// reference it -- it must embed `persistent_term:get({cover, Mod})` inline.
///
/// Pre-fix: the bump emits `Expr::Var { name: "Cref" }` as its first arg,
/// which would silently reference the parameter.  Post-fix: the first arg is
/// a `persistent_term:get(...)` `Call`.
#[test]
fn counter_add_embeds_persistent_term_get_not_free_cref_var() {
    // f(Cref) -> ok.
    // The parameter is named Cref -- the bump must NOT reference it.
    let module = Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 1,
            clauses: vec![Clause {
                patterns: vec![Expr::Var {
                    name: "Cref".parse::<Atom>().unwrap(),
                    anno: Anno::new(1),
                }],
                guards: vec![],
                body: vec![atom_expr("ok")],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    };
    let pass = Instrument {
        bump_call: counter_bump_call(),
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    let result = pass.run(module).unwrap();
    let bump = match &result.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body[0],
        _ => panic!("expected Function"),
    };
    // The bump must be counters:add(...)
    match bump {
        Expr::Call { callee, args, .. } => {
            assert!(
                is_remote_call(bump, "counters", "add"),
                "bump callee must be counters:add"
            );
            let _ = callee;
            // The FIRST arg must NOT be a Var named "Cref".
            assert!(
                !matches!(&args[0], Expr::Var { name, .. } if name.as_str() == "Cref"),
                "first arg must NOT be Var(Cref) -- it must be persistent_term:get(...)"
            );
            // The FIRST arg must be a persistent_term:get(...) call.
            assert!(
                is_remote_call(&args[0], "persistent_term", "get"),
                "first arg must be persistent_term:get({{cover, Mod}}) call"
            );
        }
        other => panic!("expected Call, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// EveryLine and EveryBranch compose
// ---------------------------------------------------------------------------

/// When both `EveryLine` and `EveryBranch` are active, instrumentation must
/// compose: the outer body gets per-line bumps AND each case arm body gets
/// an EveryBranch per-arm bump IN ADDITION to the EveryLine bump already
/// inserted by the line-dedup recursion into the arm body.
///
/// Pre-fix: the early `return` in the EveryLine branch skips EveryBranch
/// entirely, so each case arm body has exactly ONE bump (the EveryLine line
/// bump).  Post-fix: both passes compose, so each arm body has at least TWO
/// bumps (EveryBranch arm-bump + EveryLine line-bump).
#[test]
fn every_line_and_every_branch_compose() {
    // f() ->
    //   case x of      % line 2
    //     a -> ok1;    % line 3
    //     _ -> ok2     % line 4
    //   end.
    let case_expr = Expr::Case {
        subject: Box::new(Expr::Atom {
            value: "x".parse::<Atom>().unwrap(),
            anno: Anno::new(2),
        }),
        clauses: vec![
            Clause {
                patterns: vec![Expr::Atom {
                    value: "a".parse::<Atom>().unwrap(),
                    anno: Anno::new(3),
                }],
                guards: vec![],
                body: vec![Expr::Atom {
                    value: "ok1".parse::<Atom>().unwrap(),
                    anno: Anno::new(3),
                }],
                anno: Anno::new(3),
            },
            Clause {
                patterns: vec![Expr::Atom {
                    value: "_".parse::<Atom>().unwrap(),
                    anno: Anno::new(4),
                }],
                guards: vec![],
                body: vec![Expr::Atom {
                    value: "ok2".parse::<Atom>().unwrap(),
                    anno: Anno::new(4),
                }],
                anno: Anno::new(4),
            },
        ],
        anno: Anno::new(2),
    };
    let module = single_body_module(2, vec![case_expr]);

    let pass = Instrument {
        bump_call: counter_bump_call(),
        sites: vec![InstrumentSite::EveryLine, InstrumentSite::EveryBranch],
    };
    let result = pass.run(module).unwrap();
    let body = match &result.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body,
        _ => panic!("expected Function"),
    };

    // EveryLine: the outer body should have at least one bump before the case.
    assert!(
        body.iter().any(|e| is_remote_call(e, "counters", "add")),
        "EveryLine: outer body must contain a bump"
    );

    // EveryBranch + EveryLine composition: each case arm body must contain
    // at least TWO bump calls (one EveryBranch arm bump + one EveryLine line
    // bump).  Pre-fix, only one bump per arm (EveryBranch is skipped).
    let case_clauses = match body.iter().find(|e| matches!(e, Expr::Case { .. })) {
        Some(Expr::Case { clauses, .. }) => clauses,
        _ => panic!("expected a Case expression in the body"),
    };
    for (i, arm) in case_clauses.iter().enumerate() {
        let bump_count = arm
            .body
            .iter()
            .filter(|e| is_remote_call(e, "counters", "add"))
            .count();
        assert!(
            bump_count >= 2,
            "case arm {i} must have at least 2 bumps (EveryBranch + EveryLine), got {bump_count}"
        );
    }
}

// ---------------------------------------------------------------------------
// EveryBranch instruments Maybe else-clause arms
// ---------------------------------------------------------------------------

/// OTP's sys_coverage.erl:557-560 calls munge_clauses on the else-clauses of
/// a maybe expression, treating each as a branch arm.  EveryBranch must
/// prepend a bump to each else-clause body.
///
/// Pre-fix: Expr::Maybe falls through to `other => Ok(other)` in
/// instrument_branch_node, so else-clause bodies receive no per-arm bump.
/// Post-fix: a Maybe arm is added that calls instrument_branch_arms on
/// else_clauses.
#[test]
fn every_branch_instruments_maybe_else_clauses() {
    // f() ->
    //   maybe
    //     ok          % maybe body (NOT a branch arm)
    //   else
    //     a -> arm1;  % else arm 1
    //     _ -> arm2   % else arm 2
    //   end.
    let module = Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 0,
            clauses: vec![Clause {
                patterns: vec![],
                guards: vec![],
                body: vec![Expr::Maybe {
                    body: vec![atom_expr("ok")],
                    else_clauses: vec![
                        Clause {
                            patterns: vec![atom_expr("a")],
                            guards: vec![],
                            body: vec![atom_expr("arm1")],
                            anno: Anno::new(3),
                        },
                        Clause {
                            patterns: vec![atom_expr("_")],
                            guards: vec![],
                            body: vec![atom_expr("arm2")],
                            anno: Anno::new(4),
                        },
                    ],
                    anno: Anno::new(1),
                }],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    };

    let pass = Instrument {
        bump_call: counter_bump_call(),
        sites: vec![InstrumentSite::EveryBranch],
    };
    let result = pass.run(module).unwrap();

    let maybe_expr = match &result.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body[0],
        _ => panic!("expected Function"),
    };

    let (maybe_body, else_clauses) = match maybe_expr {
        Expr::Maybe {
            body, else_clauses, ..
        } => (body, else_clauses),
        other => panic!("expected Maybe, got {other:?}"),
    };

    // The maybe body is NOT a branch arm -- it must NOT have a bump prepended.
    assert!(
        !is_remote_call(&maybe_body[0], "counters", "add"),
        "maybe body must NOT have a branch bump (it is not a branch arm)"
    );

    // Each else-clause body IS a branch arm -- it must begin with a bump.
    assert_eq!(else_clauses.len(), 2, "expected two else clauses");
    for (i, arm) in else_clauses.iter().enumerate() {
        assert!(
            is_remote_call(&arm.body[0], "counters", "add"),
            "else-clause arm {i} must begin with a branch bump"
        );
    }
}

/// `EveryClauseBody` still works correctly when used alone (no EveryLine /
/// EveryBranch interaction needed here -- this is a regression guard for the
/// basic single-site path).
#[test]
fn every_line_existing_sites_unaffected() {
    let pass = Instrument {
        bump_call: counter_bump_call(),
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    // Should still work exactly as before.
    let result = pass.run(two_clause_module()).unwrap();
    match &result.forms[0] {
        Form::Function { clauses, .. } => {
            for clause in clauses {
                assert!(
                    is_remote_call(&clause.body[0], "counters", "add"),
                    "EveryClauseBody still prepends one bump"
                );
            }
        }
        _ => panic!("expected Function"),
    }
}

// ---------------------------------------------------------------------------
// EveryLine descends into comprehension qualifier source expressions
// ---------------------------------------------------------------------------

/// Build a module whose single function body is `body`.
fn module_with_body(body: Vec<Expr>) -> Module {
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

/// Count how many remote calls (module `m`, function `f`) appear anywhere
/// in `exprs`, recursively.
fn count_bumps(exprs: &[Expr], m: &str, f: &str) -> usize {
    exprs.iter().map(|e| count_bumps_expr(e, m, f)).sum()
}

fn count_bumps_expr(expr: &Expr, m: &str, f: &str) -> usize {
    let self_count = if is_remote_call(expr, m, f) { 1 } else { 0 };
    let child_count: usize = match expr {
        Expr::Call { callee, args, .. } => count_bumps_expr(callee, m, f) + count_bumps(args, m, f),
        Expr::Remote {
            module, function, ..
        } => count_bumps_expr(module, m, f) + count_bumps_expr(function, m, f),
        Expr::Case {
            subject, clauses, ..
        } => {
            count_bumps_expr(subject, m, f)
                + clauses
                    .iter()
                    .map(|c| count_bumps(&c.body, m, f))
                    .sum::<usize>()
        }
        Expr::Lc {
            elements,
            qualifiers,
            ..
        } => count_bumps(elements, m, f) + count_bumps_in_qualifiers(qualifiers, m, f),
        Expr::Bc {
            element,
            qualifiers,
            ..
        } => count_bumps_expr(element, m, f) + count_bumps_in_qualifiers(qualifiers, m, f),
        Expr::Mc {
            entries,
            qualifiers,
            ..
        } => {
            entries
                .iter()
                .map(|e| count_bumps_expr(&e.key, m, f) + count_bumps_expr(&e.value, m, f))
                .sum::<usize>()
                + count_bumps_in_qualifiers(qualifiers, m, f)
        }
        _ => 0,
    };
    self_count + child_count
}

fn count_bumps_in_qualifiers(qualifiers: &[Qualifier], m: &str, f: &str) -> usize {
    qualifiers
        .iter()
        .map(|q| match q {
            Qualifier::Generate { expr, .. } | Qualifier::BinGenerate { expr, .. } => {
                count_bumps_expr(expr, m, f)
            }
            Qualifier::MapGenerate { expr, .. } => count_bumps_expr(expr, m, f),
            Qualifier::Filter { expr, .. } => count_bumps_expr(expr, m, f),
            Qualifier::Zip { qualifiers, .. } => count_bumps_in_qualifiers(qualifiers, m, f),
        })
        .sum()
}

/// f() -> [X || X <- (case y() of A -> A; _ -> [] end)].
///
/// The case inside the generator source must receive bumps on its arms when
/// EveryLine is active.  Pre-fix: comprehension is a pass-through so the
/// inner case gets no bumps.  Post-fix: each arm body gets a bump.
#[test]
fn every_line_lc_generator_source_case_is_instrumented() {
    let inner_case = Expr::Case {
        subject: Box::new(Expr::Call {
            callee: Box::new(Expr::Atom {
                value: "y".parse::<Atom>().unwrap(),
                anno: Anno::new(2),
            }),
            args: vec![],
            anno: Anno::new(2),
        }),
        clauses: vec![
            Clause {
                patterns: vec![Expr::Var {
                    name: "A".parse::<Atom>().unwrap(),
                    anno: Anno::new(3),
                }],
                guards: vec![],
                body: vec![Expr::Var {
                    name: "A".parse::<Atom>().unwrap(),
                    anno: Anno::new(3),
                }],
                anno: Anno::new(3),
            },
            Clause {
                patterns: vec![Expr::Atom {
                    value: "_".parse::<Atom>().unwrap(),
                    anno: Anno::new(4),
                }],
                guards: vec![],
                body: vec![Expr::Nil { anno: Anno::new(4) }],
                anno: Anno::new(4),
            },
        ],
        anno: Anno::new(2),
    };

    let lc = Expr::Lc {
        elements: vec![Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(2),
        }],
        qualifiers: vec![Qualifier::Generate {
            strict: false,
            pattern: Box::new(Expr::Var {
                name: "X".parse::<Atom>().unwrap(),
                anno: Anno::new(2),
            }),
            expr: Box::new(inner_case),
            anno: Anno::new(2),
        }],
        anno: Anno::new(2),
    };

    let module = module_with_body(vec![lc]);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    let result = pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    // Minimum: 1 bump for the Lc expression itself + 2 for the case arms.
    assert!(
        seen.len() >= 3,
        "expected at least 3 bumps (lc + 2 case arms in generator), got {}: {seen:?}",
        seen.len()
    );

    let body = match &result.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body,
        _ => panic!("expected Function"),
    };
    let inside_lc_bumps = count_bumps(body, "t", "bump");
    assert!(
        inside_lc_bumps >= 2,
        "expected bumps inside the Lc generator source case (>=2), got {inside_lc_bumps}"
    );
}

/// f() -> << <<>> || <<X>> <= (case y() of A -> <<A>>; _ -> <<>> end) >>.
///
/// The case inside the bitstring generator source must receive bumps.
#[test]
fn every_line_bc_generator_source_case_is_instrumented() {
    let inner_case = Expr::Case {
        subject: Box::new(Expr::Call {
            callee: Box::new(Expr::Atom {
                value: "y".parse::<Atom>().unwrap(),
                anno: Anno::new(2),
            }),
            args: vec![],
            anno: Anno::new(2),
        }),
        clauses: vec![
            Clause {
                patterns: vec![Expr::Var {
                    name: "A".parse::<Atom>().unwrap(),
                    anno: Anno::new(3),
                }],
                guards: vec![],
                body: vec![Expr::Bin {
                    elements: vec![],
                    anno: Anno::new(3),
                }],
                anno: Anno::new(3),
            },
            Clause {
                patterns: vec![Expr::Atom {
                    value: "_".parse::<Atom>().unwrap(),
                    anno: Anno::new(4),
                }],
                guards: vec![],
                body: vec![Expr::Bin {
                    elements: vec![],
                    anno: Anno::new(4),
                }],
                anno: Anno::new(4),
            },
        ],
        anno: Anno::new(2),
    };

    let bc = Expr::Bc {
        element: Box::new(Expr::Bin {
            elements: vec![],
            anno: Anno::new(2),
        }),
        qualifiers: vec![Qualifier::BinGenerate {
            strict: false,
            // A binary generator's pattern is itself a binary pattern
            // (erl_parse.yrl:420-421 require `<<...>>` on the left of
            // `<=`), so the fixture uses `<<X>>`, not a bare variable.
            pattern: Box::new(Expr::Bin {
                elements: vec![BinElement {
                    value: Box::new(Expr::Var {
                        name: "X".parse::<Atom>().unwrap(),
                        anno: Anno::new(2),
                    }),
                    size: None,
                    type_specs: vec![],
                    anno: Anno::new(2),
                }],
                anno: Anno::new(2),
            }),
            expr: Box::new(inner_case),
            anno: Anno::new(2),
        }],
        anno: Anno::new(2),
    };

    let module = module_with_body(vec![bc]);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    let result = pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    assert!(
        seen.len() >= 2,
        "expected at least 2 bumps (2 case arms in bc generator), got {}: {seen:?}",
        seen.len()
    );

    let body = match &result.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body,
        _ => panic!("expected Function"),
    };
    let inside_bc_bumps = count_bumps(body, "t", "bump");
    assert!(
        inside_bc_bumps >= 2,
        "expected bumps inside the Bc generator source case (>=2), got {inside_bc_bumps}"
    );
}

/// f() -> #{K => V || K := V <- (case y() of A -> A; _ -> #{} end)}.
///
/// The case inside the map generator source must receive bumps.
#[test]
fn every_line_mc_generator_source_case_is_instrumented() {
    let inner_case = Expr::Case {
        subject: Box::new(Expr::Call {
            callee: Box::new(Expr::Atom {
                value: "y".parse::<Atom>().unwrap(),
                anno: Anno::new(2),
            }),
            args: vec![],
            anno: Anno::new(2),
        }),
        clauses: vec![
            Clause {
                patterns: vec![Expr::Var {
                    name: "A".parse::<Atom>().unwrap(),
                    anno: Anno::new(3),
                }],
                guards: vec![],
                body: vec![Expr::Var {
                    name: "A".parse::<Atom>().unwrap(),
                    anno: Anno::new(3),
                }],
                anno: Anno::new(3),
            },
            Clause {
                patterns: vec![Expr::Atom {
                    value: "_".parse::<Atom>().unwrap(),
                    anno: Anno::new(4),
                }],
                guards: vec![],
                body: vec![Expr::Map {
                    entries: vec![],
                    anno: Anno::new(4),
                }],
                anno: Anno::new(4),
            },
        ],
        anno: Anno::new(2),
    };

    let mc = Expr::Mc {
        entries: vec![MapEntry {
            kind: MapEntryKind::Assoc,
            key: Expr::Var {
                name: "K".parse::<Atom>().unwrap(),
                anno: Anno::new(2),
            },
            value: Expr::Var {
                name: "V".parse::<Atom>().unwrap(),
                anno: Anno::new(2),
            },
            anno: Anno::new(2),
        }],
        qualifiers: vec![Qualifier::MapGenerate {
            strict: false,
            key_pattern: Box::new(Expr::Var {
                name: "K".parse::<Atom>().unwrap(),
                anno: Anno::new(2),
            }),
            value_pattern: Box::new(Expr::Var {
                name: "V".parse::<Atom>().unwrap(),
                anno: Anno::new(2),
            }),
            expr: Box::new(inner_case),
            anno: Anno::new(2),
        }],
        anno: Anno::new(2),
    };

    let module = module_with_body(vec![mc]);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    let result = pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    assert!(
        seen.len() >= 2,
        "expected at least 2 bumps (2 case arms in mc generator), got {}: {seen:?}",
        seen.len()
    );

    let body = match &result.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body,
        _ => panic!("expected Function"),
    };
    let inside_mc_bumps = count_bumps(body, "t", "bump");
    assert!(
        inside_mc_bumps >= 2,
        "expected bumps inside the Mc generator source case (>=2), got {inside_mc_bumps}"
    );
}

/// f() -> [X || X <- some_list, (case X of 0 -> false; _ -> true end)].
///
/// The case inside the filter expression must receive bumps.
#[test]
fn every_line_lc_filter_case_is_instrumented() {
    let filter_case = Expr::Case {
        subject: Box::new(Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(3),
        }),
        clauses: vec![
            Clause {
                patterns: vec![Expr::Integer {
                    value: 0,
                    anno: Anno::new(4),
                }],
                guards: vec![],
                body: vec![Expr::Atom {
                    value: "false".parse::<Atom>().unwrap(),
                    anno: Anno::new(4),
                }],
                anno: Anno::new(4),
            },
            Clause {
                patterns: vec![Expr::Atom {
                    value: "_".parse::<Atom>().unwrap(),
                    anno: Anno::new(5),
                }],
                guards: vec![],
                body: vec![Expr::Atom {
                    value: "true".parse::<Atom>().unwrap(),
                    anno: Anno::new(5),
                }],
                anno: Anno::new(5),
            },
        ],
        anno: Anno::new(3),
    };

    let lc = Expr::Lc {
        elements: vec![Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(2),
        }],
        qualifiers: vec![
            Qualifier::Generate {
                strict: false,
                pattern: Box::new(Expr::Var {
                    name: "X".parse::<Atom>().unwrap(),
                    anno: Anno::new(2),
                }),
                expr: Box::new(Expr::Atom {
                    value: "some_list".parse::<Atom>().unwrap(),
                    anno: Anno::new(2),
                }),
                anno: Anno::new(2),
            },
            Qualifier::Filter {
                expr: Box::new(filter_case),
                anno: Anno::new(3),
            },
        ],
        anno: Anno::new(2),
    };

    let module = module_with_body(vec![lc]);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    let result = pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    assert!(
        seen.len() >= 2,
        "expected at least 2 bumps (2 case arms inside filter), got {}: {seen:?}",
        seen.len()
    );

    let body = match &result.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body,
        _ => panic!("expected Function"),
    };
    let inside_bumps = count_bumps(body, "t", "bump");
    assert!(
        inside_bumps >= 2,
        "expected bumps inside the filter case arms (>=2), got {inside_bumps}"
    );
}

// ---------------------------------------------------------------------------
// EveryBranch descends into comprehension filter qualifier expressions
// ---------------------------------------------------------------------------

/// f() -> [X || X <- some_list, (case X of 0 -> false; _ -> true end)].
///
/// A `case` nested inside a comprehension filter qualifier is a branch node
/// and must receive per-arm branch counters under EveryBranch -- matching
/// EveryLine's own descent (see `every_line_lc_filter_case_is_instrumented`)
/// and OTP `sys_coverage.erl` munge_qs, which munges filter expressions via
/// munge_expr (full recursion).
///
/// Pre-fix the bottom-up walker returned `Qualifier::Filter` verbatim, so the
/// closure never reached the nested case and no branch counters were placed.
#[test]
fn every_branch_lc_filter_case_is_instrumented() {
    let filter_case = Expr::Case {
        subject: Box::new(Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(3),
        }),
        clauses: vec![
            Clause {
                patterns: vec![Expr::Integer {
                    value: 0,
                    anno: Anno::new(4),
                }],
                guards: vec![],
                body: vec![Expr::Atom {
                    value: "false".parse::<Atom>().unwrap(),
                    anno: Anno::new(4),
                }],
                anno: Anno::new(4),
            },
            Clause {
                patterns: vec![Expr::Atom {
                    value: "_".parse::<Atom>().unwrap(),
                    anno: Anno::new(5),
                }],
                guards: vec![],
                body: vec![Expr::Atom {
                    value: "true".parse::<Atom>().unwrap(),
                    anno: Anno::new(5),
                }],
                anno: Anno::new(5),
            },
        ],
        anno: Anno::new(3),
    };

    let lc = Expr::Lc {
        elements: vec![Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(2),
        }],
        qualifiers: vec![
            Qualifier::Generate {
                strict: false,
                pattern: Box::new(Expr::Var {
                    name: "X".parse::<Atom>().unwrap(),
                    anno: Anno::new(2),
                }),
                expr: Box::new(Expr::Atom {
                    value: "some_list".parse::<Atom>().unwrap(),
                    anno: Anno::new(2),
                }),
                anno: Anno::new(2),
            },
            Qualifier::Filter {
                expr: Box::new(filter_case),
                anno: Anno::new(3),
            },
        ],
        anno: Anno::new(2),
    };

    let module = module_with_body(vec![lc]);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryBranch],
    };
    let result = pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    assert!(
        seen.len() >= 2,
        "expected at least 2 branch bumps (2 case arms inside filter), got {}: {seen:?}",
        seen.len()
    );

    let body = match &result.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body,
        _ => panic!("expected Function"),
    };
    let inside_bumps = count_bumps(body, "t", "bump");
    assert!(
        inside_bumps >= 2,
        "expected branch bumps inside the filter case arms (>=2), got {inside_bumps}"
    );
}

// ---------------------------------------------------------------------------
// EveryLine line-0 (compiler-generated) expressions get a bump
// ---------------------------------------------------------------------------

/// OTP's munge_body (sys_coverage.erl:297-311) bumps every new line including
/// line 0; line 0 marks compiler-generated expressions. EveryLine must not
/// skip them.
#[test]
fn every_line_bumps_line_zero_expression() {
    // f() -> <expr@0>, <expr@5>.
    let stmts = vec![expr_at(0), expr_at(5)];
    let module = single_body_module(1, stmts);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    assert_eq!(
        seen,
        vec![(0, 0), (1, 5)],
        "line-0 expression must receive a bump (no `line > 0` guard): {seen:?}"
    );
}

// ---------------------------------------------------------------------------
// EveryLine recurses into `catch` argument
// ---------------------------------------------------------------------------

/// OTP's munge_expr recurses into the catch argument (sys_coverage.erl:504-506).
/// A `case` nested in a `catch` must get its arm bodies instrumented.
#[test]
fn every_line_descends_into_catch_argument() {
    // f() -> catch case X of a -> b end.   (catch@2, case@2, arm body@3)
    let inner_case = Expr::Case {
        subject: Box::new(Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(2),
        }),
        clauses: vec![Clause {
            patterns: vec![Expr::Atom {
                value: "a".parse::<Atom>().unwrap(),
                anno: Anno::new(3),
            }],
            guards: vec![],
            body: vec![Expr::Atom {
                value: "b".parse::<Atom>().unwrap(),
                anno: Anno::new(3),
            }],
            anno: Anno::new(3),
        }],
        anno: Anno::new(2),
    };
    let catch = Expr::Catch {
        expr: Box::new(inner_case),
        anno: Anno::new(2),
    };
    let module = single_body_module(1, vec![catch]);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    let lines: Vec<u32> = seen.iter().map(|(_, l)| *l).collect();
    assert!(
        lines.contains(&3),
        "the case arm body inside `catch` must get a line-3 bump: {seen:?}"
    );
}

// ---------------------------------------------------------------------------
// EveryLine recurses into `receive ... after` timeout expression
// ---------------------------------------------------------------------------

/// OTP's munge_expr for receive descends into the timeout expression
/// (sys_coverage.erl:541-546). A `case` in the timeout expr must be
/// instrumented.
#[test]
fn every_line_descends_into_receive_timeout_expr() {
    // f() ->
    //   receive
    //     msg -> got
    //   after (case X of a -> 1 end) ->   % case@4, arm body@5
    //     timed_out
    //   end.
    let timeout_case = Expr::Case {
        subject: Box::new(Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(4),
        }),
        clauses: vec![Clause {
            patterns: vec![Expr::Atom {
                value: "a".parse::<Atom>().unwrap(),
                anno: Anno::new(5),
            }],
            guards: vec![],
            body: vec![Expr::Integer {
                value: 1,
                anno: Anno::new(5),
            }],
            anno: Anno::new(5),
        }],
        anno: Anno::new(4),
    };
    let recv = Expr::Receive {
        clauses: vec![Clause {
            patterns: vec![Expr::Atom {
                value: "msg".parse::<Atom>().unwrap(),
                anno: Anno::new(3),
            }],
            guards: vec![],
            body: vec![Expr::Atom {
                value: "got".parse::<Atom>().unwrap(),
                anno: Anno::new(3),
            }],
            anno: Anno::new(3),
        }],
        after_clause: Some(erly_syntax::erl_ast::ReceiveAfter {
            timeout: Box::new(timeout_case),
            body: vec![Expr::Atom {
                value: "timed_out".parse::<Atom>().unwrap(),
                anno: Anno::new(6),
            }],
            anno: Anno::new(6),
        }),
        anno: Anno::new(2),
    };
    let module = single_body_module(1, vec![recv]);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    let lines: Vec<u32> = seen.iter().map(|(_, l)| *l).collect();
    assert!(
        lines.contains(&5),
        "the case arm body inside the receive timeout expr must get a line-5 bump: {seen:?}"
    );
}

// ---------------------------------------------------------------------------
// EveryLine wraps the comprehension head so its own line gets a bump
// ---------------------------------------------------------------------------

/// OTP wraps the comprehension head in `?BLOCK1` (sys_coverage.erl:624), which
/// triggers a line bump for the head expression's own source line. erly must
/// emit that head-line bump.
#[test]
fn every_line_comprehension_head_gets_line_bump() {
    // f(L) -> [ X + 1     % head X+1 on line 7 (distinct from the Lc/generator
    //           || X <- L ].   line 2) so the line-7 bump can ONLY come from
    //                          the head-block wrap, not the outer Lc line bump.
    let head = Expr::BinOp {
        op: erly_syntax::erl_ast::BinOpKind::Add,
        left: Box::new(Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(7),
        }),
        right: Box::new(Expr::Integer {
            value: 1,
            anno: Anno::new(7),
        }),
        anno: Anno::new(7),
    };
    let lc = Expr::Lc {
        elements: vec![head],
        qualifiers: vec![Qualifier::Generate {
            strict: false,
            pattern: Box::new(Expr::Var {
                name: "X".parse::<Atom>().unwrap(),
                anno: Anno::new(2),
            }),
            expr: Box::new(Expr::Var {
                name: "L".parse::<Atom>().unwrap(),
                anno: Anno::new(2),
            }),
            anno: Anno::new(2),
        }],
        anno: Anno::new(2),
    };
    let module = single_body_module(1, vec![lc]);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    let result = pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    let lines: Vec<u32> = seen.iter().map(|(_, l)| *l).collect();
    assert!(
        lines.contains(&7),
        "the comprehension head's own line (7) must get a bump: {seen:?}"
    );

    // Structural: the head is now a block whose body starts with a bump.
    // The outer clause body also gets a line bump prepended for the Lc
    // expression, so locate the Lc rather than assuming an index.
    let body = match &result.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body,
        _ => panic!("expected Function"),
    };
    let lc = body
        .iter()
        .find(|e| matches!(e, Expr::Lc { .. }))
        .expect("an Lc must remain in the body");
    match lc {
        Expr::Lc { elements, .. } => match &elements[0] {
            Expr::Block {
                body: head_body, ..
            } => {
                assert!(
                    is_remote_call(&head_body[0], "t", "bump"),
                    "wrapped head block must start with a bump call"
                );
            }
            other => panic!("comprehension head must be block-wrapped, got {other:?}"),
        },
        _ => unreachable!("matched Lc above"),
    }
}

// ---------------------------------------------------------------------------
// CounterAdd emits one-based `counters` slots
// ---------------------------------------------------------------------------

/// `counters` positions are one-based (`counters.erl`), so the built-in
/// CounterAdd template must translate the zero-based site ordinal to
/// `Index + 1` in the emitted call. The first emitted site names slot 1,
/// never the out-of-contract slot 0.
#[test]
fn counter_add_emits_one_based_slots() {
    let module = two_clause_module();
    let pass = Instrument {
        bump_call: counter_bump_call(),
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    let result = pass.run(module).unwrap();

    let mut slots = Vec::new();
    for form in &result.forms {
        let Form::Function { clauses, .. } = form else {
            continue;
        };
        for clause in clauses {
            let bump = &clause.body[0];
            let Expr::Call { args, .. } = bump else {
                panic!("expected counters:add call, got {bump:?}");
            };
            assert!(is_remote_call(bump, "counters", "add"));
            let Expr::Integer { value, .. } = &args[1] else {
                panic!("second arg must be the slot index, got {:?}", args[1]);
            };
            slots.push(*value);
        }
    }
    assert_eq!(
        slots,
        vec![1, 2],
        "slots must be one-based in emission order"
    );
}

// ---------------------------------------------------------------------------
// EveryLine descends into the case subject
// ---------------------------------------------------------------------------

/// OTP's munge_expr munges the case subject before the clauses
/// (sys_coverage.erl:528-537). A body-bearing construct inside the
/// subject must get line sites through the EveryLine walk.
#[test]
fn every_line_descends_into_case_subject() {
    // f() -> case (case Y of y1 -> y2 end) of a -> b end.
    // inner case@2, its arm body@2 (same line, different sequence).
    // Give the inner arm body a distinct line so its bump can only come
    // from descending into the subject.
    let inner_case = Expr::Case {
        subject: Box::new(Expr::Var {
            name: "Y".parse::<Atom>().unwrap(),
            anno: Anno::new(2),
        }),
        clauses: vec![Clause {
            patterns: vec![Expr::Atom {
                value: "y1".parse::<Atom>().unwrap(),
                anno: Anno::new(4),
            }],
            guards: vec![],
            body: vec![Expr::Atom {
                value: "y2".parse::<Atom>().unwrap(),
                anno: Anno::new(5),
            }],
            anno: Anno::new(4),
        }],
        anno: Anno::new(2),
    };
    let outer_case = Expr::Case {
        subject: Box::new(inner_case),
        clauses: vec![Clause {
            patterns: vec![Expr::Atom {
                value: "a".parse::<Atom>().unwrap(),
                anno: Anno::new(3),
            }],
            guards: vec![],
            body: vec![Expr::Atom {
                value: "b".parse::<Atom>().unwrap(),
                anno: Anno::new(3),
            }],
            anno: Anno::new(3),
        }],
        anno: Anno::new(2),
    };
    let module = single_body_module(1, vec![outer_case]);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    let lines: Vec<u32> = seen.iter().map(|(_, l)| *l).collect();
    assert!(
        lines.contains(&5),
        "the inner case arm body inside the case subject must get a line-5 bump: {seen:?}"
    );
}

// ---------------------------------------------------------------------------
// EveryLine descends into ordinary expression carriers
// ---------------------------------------------------------------------------

/// OTP's munge_expr descends into the evaluated children of `match`,
/// `tuple`, `cons`, maps, records, operators, calls, and bitstring
/// elements (sys_coverage.erl:457-515). Body-bearing constructs nested
/// inside those carriers must get line sites.
#[test]
fn every_line_descends_into_expression_carriers() {
    // f() ->
    //   { case Y of y1 -> y2 end,            % inner arm body line 5
    //     (begin Z end) = case W of w -> x end },  % match RHS arm body line 8
    let inner_case_y = Expr::Case {
        subject: Box::new(Expr::Var {
            name: "Y".parse::<Atom>().unwrap(),
            anno: Anno::new(2),
        }),
        clauses: vec![Clause {
            patterns: vec![Expr::Atom {
                value: "y1".parse::<Atom>().unwrap(),
                anno: Anno::new(4),
            }],
            guards: vec![],
            body: vec![Expr::Atom {
                value: "y2".parse::<Atom>().unwrap(),
                anno: Anno::new(5),
            }],
            anno: Anno::new(4),
        }],
        anno: Anno::new(2),
    };
    let inner_case_w = Expr::Case {
        subject: Box::new(Expr::Var {
            name: "W".parse::<Atom>().unwrap(),
            anno: Anno::new(6),
        }),
        clauses: vec![Clause {
            patterns: vec![Expr::Atom {
                value: "w".parse::<Atom>().unwrap(),
                anno: Anno::new(7),
            }],
            guards: vec![],
            body: vec![Expr::Atom {
                value: "x".parse::<Atom>().unwrap(),
                anno: Anno::new(8),
            }],
            anno: Anno::new(7),
        }],
        anno: Anno::new(6),
    };
    let tuple = Expr::Tuple {
        elements: vec![
            inner_case_y,
            Expr::Match {
                pattern: Box::new(Expr::Block {
                    body: vec![Expr::Var {
                        name: "Z".parse::<Atom>().unwrap(),
                        anno: Anno::new(3),
                    }],
                    anno: Anno::new(3),
                }),
                expr: Box::new(inner_case_w),
                anno: Anno::new(6),
            },
        ],
        anno: Anno::new(2),
    };
    let module = single_body_module(1, vec![tuple]);

    let (bump, pairs) = custom_recording_bump();
    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryLine],
    };
    pass.run(module).unwrap();

    let seen = pairs.lock().unwrap().clone();
    let lines: Vec<u32> = seen.iter().map(|(_, l)| *l).collect();
    assert!(
        lines.contains(&5),
        "the case arm body inside the tuple element must get a line-5 bump: {seen:?}"
    );
    assert!(
        lines.contains(&8),
        "the case arm body inside the match RHS must get a line-8 bump: {seen:?}"
    );
}

// ---------------------------------------------------------------------------
// EveryBranch keeps try `of` and `catch` arm families distinct
// ---------------------------------------------------------------------------

/// A `try` node carries two independent arm families. The `catch` arms
/// must report their own [`BranchKind`] so readers can distinguish a
/// catch arm from an `of` arm of the same node when `(node_line, index,
/// total)` would otherwise repeat.
#[test]
fn every_branch_try_of_and_catch_arm_kinds_differ() {
    // f() ->
    //   try ok of        % try@2, of arm body@3
    //     X -> X
    //   catch _:_ -> err end.   % catch arm body@5
    let kinds: Arc<std::sync::Mutex<Vec<Option<BranchKind>>>> =
        Arc::new(std::sync::Mutex::new(Vec::new()));
    let kinds_clone = Arc::clone(&kinds);
    let bump = BumpCall {
        module: "t".parse::<Atom>().unwrap(),
        function: "bump".parse::<Atom>().unwrap(),
        args_template: BumpArgsTemplate::Custom(Arc::new(move |ctx: &InstrumentContext| {
            kinds_clone.lock().unwrap().push(ctx.branch_kind);
            vec![]
        })),
    };
    let try_expr = Expr::Try {
        body: vec![Expr::Atom {
            value: "ok".parse::<Atom>().unwrap(),
            anno: Anno::new(2),
        }],
        of_clauses: vec![Clause {
            patterns: vec![Expr::Var {
                name: "X".parse::<Atom>().unwrap(),
                anno: Anno::new(3),
            }],
            guards: vec![],
            body: vec![Expr::Var {
                name: "X".parse::<Atom>().unwrap(),
                anno: Anno::new(3),
            }],
            anno: Anno::new(3),
        }],
        catch_clauses: vec![Clause {
            patterns: vec![
                Expr::Var {
                    name: "_".parse::<Atom>().unwrap(),
                    anno: Anno::new(5),
                },
                Expr::Var {
                    name: "_".parse::<Atom>().unwrap(),
                    anno: Anno::new(5),
                },
            ],
            guards: vec![],
            body: vec![Expr::Atom {
                value: "err".parse::<Atom>().unwrap(),
                anno: Anno::new(5),
            }],
            anno: Anno::new(5),
        }],
        after_body: vec![],
        anno: Anno::new(2),
    };
    let module = single_body_module(1, vec![try_expr]);

    let pass = Instrument {
        bump_call: bump,
        sites: vec![InstrumentSite::EveryBranch],
    };
    pass.run(module).unwrap();

    let seen = kinds.lock().unwrap().clone();
    assert_eq!(
        seen.iter().filter(|k| **k == Some(BranchKind::Try)).count(),
        1,
        "exactly one `of` arm site, got {seen:?}"
    );
    assert_eq!(
        seen.iter()
            .filter(|k| **k == Some(BranchKind::TryCatch))
            .count(),
        1,
        "exactly one catch arm site with its own kind, got {seen:?}"
    );
}
