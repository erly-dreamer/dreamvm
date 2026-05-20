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
