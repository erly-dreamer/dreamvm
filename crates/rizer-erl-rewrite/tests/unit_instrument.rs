// Unit tests for the Instrument pass.

use std::sync::Arc;

use rizer_erl_ast::{Anno, Clause, Expr, Form, Module};
use rizer_erl_rewrite::{
    BumpArgsTemplate, BumpCall, Instrument, InstrumentContext, InstrumentSite, Pass,
};
use rizer_symbols::{Atom, FunctionRef, ModuleRef};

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
            for clause in clauses {
                // First expr must be the bump call.
                assert!(
                    is_remote_call(&clause.body[0], "counters", "add"),
                    "first expr must be counters:add bump"
                );
                // Original body still present after the bump.
                assert!(clause.body.len() >= 2, "original body must follow bump");
            }
        }
        _ => panic!("expected Function"),
    }
}

#[test]
fn functions_site_instruments_only_matching_ref() {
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
    let result = pass.run(two_clause_module()).unwrap();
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
}

#[test]
fn custom_args_template_invoked() {
    let called = Arc::new(std::sync::Mutex::new(false));
    let called_clone = Arc::clone(&called);
    let pass = Instrument {
        bump_call: BumpCall {
            module: "my_mod".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::Custom(Arc::new(move |_ctx| {
                *called_clone.lock().unwrap() = true;
                vec![]
            })),
        },
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    pass.run(two_clause_module()).unwrap();
    assert!(
        *called.lock().unwrap(),
        "Custom args builder must have been called"
    );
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
            // Guard unchanged.
            assert_eq!(
                clauses[0].guards.len(),
                1,
                "guard sequence must not be modified"
            );
            assert!(
                matches!(&clauses[0].guards[0][0], Expr::Atom { value, .. } if value.as_str() == "true")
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
// F-0001: CounterAdd embeds persistent_term:get instead of free Cref var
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
// F-0003: EveryLine and EveryBranch compose instead of short-circuit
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
// F-0009: EveryBranch instruments Maybe else-clause arms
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
