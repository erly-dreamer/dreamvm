// Unit tests for the Uninstrument pass.

use rizer_erl_ast::{Anno, Clause, Expr, Form, Module};
use rizer_erl_rewrite::{
    BumpArgsTemplate, BumpCall, Instrument, InstrumentSite, Pass, Uninstrument,
};
use rizer_symbols::Atom;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn atom_expr(s: &str) -> Expr {
    Expr::Atom {
        value: s.parse::<Atom>().unwrap(),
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

fn first_body(module: &Module) -> &[Expr] {
    match &module.forms[0] {
        Form::Function { clauses, .. } => &clauses[0].body,
        _ => panic!("expected Function form"),
    }
}

fn make_bump_call(m: &str, f: &str) -> Expr {
    Expr::Call {
        callee: Box::new(Expr::Remote {
            module: Box::new(Expr::Atom {
                value: m.parse::<Atom>().unwrap(),
                anno: Anno::new(1),
            }),
            function: Box::new(Expr::Atom {
                value: f.parse::<Atom>().unwrap(),
                anno: Anno::new(1),
            }),
            anno: Anno::new(1),
        }),
        args: vec![],
        anno: Anno::new(1),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[test]
fn removes_bump_calls_from_body() {
    let bump = make_bump_call("cov", "bump");
    let module = simple_module(vec![bump, atom_expr("ok")]);
    let pass = Uninstrument {
        bump_call_module: "cov".parse::<Atom>().unwrap(),
        bump_call_function: "bump".parse::<Atom>().unwrap(),
    };
    let result = pass.run(module).unwrap();
    let body = first_body(&result);
    assert_eq!(body.len(), 1, "bump call should have been removed");
    assert!(matches!(&body[0], Expr::Atom { value, .. } if value.as_str() == "ok"));
}

#[test]
fn does_not_remove_non_matching_calls() {
    let other_call = make_bump_call("other", "func");
    let module = simple_module(vec![other_call, atom_expr("ok")]);
    let pass = Uninstrument {
        bump_call_module: "cov".parse::<Atom>().unwrap(),
        bump_call_function: "bump".parse::<Atom>().unwrap(),
    };
    let result = pass.run(module).unwrap();
    let body = first_body(&result);
    assert_eq!(body.len(), 2, "non-matching call must not be removed");
}

#[test]
fn empty_body_gets_synthetic_ok_atom() {
    // If every expression in the body is a bump call, removal would leave
    // an empty body (illegal in Erlang). The pass must insert `ok`.
    let bump = make_bump_call("cov", "bump");
    let module = simple_module(vec![bump]);
    let pass = Uninstrument {
        bump_call_module: "cov".parse::<Atom>().unwrap(),
        bump_call_function: "bump".parse::<Atom>().unwrap(),
    };
    let result = pass.run(module).unwrap();
    let body = first_body(&result);
    assert_eq!(
        body.len(),
        1,
        "synthetic ok must be inserted for empty body"
    );
    assert!(
        matches!(&body[0], Expr::Atom { value, .. } if value.as_str() == "ok"),
        "synthetic placeholder must be the atom `ok`"
    );
}

#[test]
fn round_trip_instrument_uninstrument() {
    // For a module with no pre-existing calls to the bump M:F,
    // Uninstrument(Instrument(m)) == m.
    let module = simple_module(vec![atom_expr("original")]);
    let instr = Instrument {
        bump_call: BumpCall {
            module: "cov".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::CounterAdd,
        },
        sites: vec![InstrumentSite::EveryClauseBody],
    };
    let uninstr = Uninstrument {
        bump_call_module: "cov".parse::<Atom>().unwrap(),
        bump_call_function: "bump".parse::<Atom>().unwrap(),
    };
    let instrumented = instr.run(module.clone()).unwrap();
    let restored = uninstr.run(instrumented).unwrap();
    assert_eq!(
        module, restored,
        "Uninstrument(Instrument(m)) must equal the original module"
    );
}

#[test]
fn uninstrument_inside_case_clauses() {
    // Bumps inside case clause bodies must also be removed.
    let bump = make_bump_call("cov", "bump");
    let module = Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 0,
            clauses: vec![Clause {
                patterns: vec![],
                guards: vec![],
                body: vec![Expr::Case {
                    subject: Box::new(atom_expr("x")),
                    clauses: vec![Clause {
                        patterns: vec![atom_expr("_")],
                        guards: vec![],
                        body: vec![bump, atom_expr("ok")],
                        anno: Anno::new(2),
                    }],
                    anno: Anno::new(2),
                }],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    };
    let pass = Uninstrument {
        bump_call_module: "cov".parse::<Atom>().unwrap(),
        bump_call_function: "bump".parse::<Atom>().unwrap(),
    };
    let result = pass.run(module).unwrap();
    match &result.forms[0] {
        Form::Function { clauses, .. } => match &clauses[0].body[0] {
            Expr::Case {
                clauses: case_clauses,
                ..
            } => {
                assert_eq!(case_clauses[0].body.len(), 1);
                assert!(
                    matches!(&case_clauses[0].body[0], Expr::Atom { value, .. } if value.as_str() == "ok"),
                    "bump inside case clause body must be removed"
                );
            }
            _ => panic!("expected Case"),
        },
        _ => panic!("expected Function"),
    }
}
