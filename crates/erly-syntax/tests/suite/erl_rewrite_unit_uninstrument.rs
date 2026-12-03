// Unit tests for the Uninstrument pass.

use erly_symbols::Atom;
use erly_syntax::erl_ast::{Anno, Clause, Expr, Form, Module};
use erly_syntax::erl_rewrite::{
    BumpArgsTemplate, BumpCall, Instrument, InstrumentSite, Pass, RewriteError, Uninstrument,
};

fn instrument_uninstrument(module: Module) -> Module {
    let instr = Instrument {
        bump_call: BumpCall {
            module: "cov".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::CounterAdd,
        },
        sites: vec![InstrumentSite::EveryLine],
    };
    let uninstr = Uninstrument {
        bump_call_module: "cov".parse::<Atom>().unwrap(),
        bump_call_function: "bump".parse::<Atom>().unwrap(),
    };
    let instrumented = instr.run(module.clone()).unwrap();
    uninstr.run(instrumented).unwrap()
}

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
fn errors_on_bump_call_collision_with_original_source() {
    // If every expression in some clause body is a call to the configured
    // bump M:F, the user's source calls the same M:F we are stripping --
    // removing all of them silently would hand back a Module whose
    // semantics diverge from the original. Surface as a typed
    // RewriteError::BumpCallCollision carrying the offending FunctionRef
    // and the clause anno so the consumer knows which function had the
    // problem and can pick a different bump M:F.
    //
    // Round-trip path (Uninstrument(Instrument(m)) == m) never hits this:
    // Instrument always prepends to a non-empty body, so removing the
    // prepended bump leaves the original body intact.
    let bump = make_bump_call("cov", "bump");
    let module = simple_module(vec![bump]);
    let pass = Uninstrument {
        bump_call_module: "cov".parse::<Atom>().unwrap(),
        bump_call_function: "bump".parse::<Atom>().unwrap(),
    };
    let err = pass.run(module).unwrap_err();
    match err {
        RewriteError::BumpCallCollision { function, anno } => {
            assert_eq!(function.name().as_str(), "f");
            assert_eq!(function.arity(), 0);
            assert_eq!(anno.line, 1, "anno should point at the clause");
        }
        other => panic!("expected BumpCallCollision, got {other:?}"),
    }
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

// ---------------------------------------------------------------------------
// Uninstrument descends into Maybe / MaybeMatch
// ---------------------------------------------------------------------------

/// Round-trip for a module containing a `maybe ... else ... end` expression.
///
/// EveryLine instruments the maybe body and else-clause bodies.
/// Uninstrument must strip those bumps; otherwise the round-trip contract
/// `Uninstrument(Instrument(m)) == m` is broken.
#[test]
fn round_trip_instrument_uninstrument_maybe_expr() {
    // f() ->
    //   maybe
    //     ok       % line 2: maybe body
    //   else
    //     _ -> err % line 4: else clause body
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
                    body: vec![Expr::Atom {
                        value: "ok".parse::<Atom>().unwrap(),
                        anno: Anno::new(2),
                    }],
                    else_clauses: vec![Clause {
                        patterns: vec![Expr::Atom {
                            value: "_".parse::<Atom>().unwrap(),
                            anno: Anno::new(4),
                        }],
                        guards: vec![],
                        body: vec![Expr::Atom {
                            value: "err".parse::<Atom>().unwrap(),
                            anno: Anno::new(4),
                        }],
                        anno: Anno::new(4),
                    }],
                    anno: Anno::new(1),
                }],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    };
    let restored = instrument_uninstrument(module.clone());
    assert_eq!(
        module, restored,
        "Uninstrument(Instrument(m)) must equal original for maybe expressions"
    );
}

// ---------------------------------------------------------------------------
// Uninstrument descends into comprehension qualifiers (Lc/Bc/Mc)
// ---------------------------------------------------------------------------

/// A list comprehension whose filter qualifier is a `begin ... end` block
/// containing a `case`. Both EveryLine (per-line bumps inside the block) and
/// EveryBranch (branch counters inside the case arm) place bump calls *inside*
/// the comprehension. Uninstrument must descend into the qualifier expression
/// to strip them, or the round-trip contract breaks.
fn comprehension_module() -> Module {
    // f(L) ->
    //   [ X || X <- L,
    //          begin                  % line 3: block
    //            case X of            % line 4: case (branch node)
    //              _ -> true          % line 4
    //            end
    //          end ].
    let case_in_filter = Expr::Case {
        subject: Box::new(Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(4),
        }),
        clauses: vec![Clause {
            patterns: vec![Expr::Var {
                name: "_".parse::<Atom>().unwrap(),
                anno: Anno::new(4),
            }],
            guards: vec![],
            body: vec![Expr::Atom {
                value: "true".parse::<Atom>().unwrap(),
                anno: Anno::new(4),
            }],
            anno: Anno::new(4),
        }],
        anno: Anno::new(4),
    };
    let lc = Expr::Lc {
        elements: vec![Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(2),
        }],
        qualifiers: vec![
            erly_syntax::erl_ast::Qualifier::Generate {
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
            },
            erly_syntax::erl_ast::Qualifier::Filter {
                expr: Box::new(Expr::Block {
                    body: vec![case_in_filter],
                    anno: Anno::new(3),
                }),
                anno: Anno::new(3),
            },
        ],
        anno: Anno::new(2),
    };
    Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 1,
            clauses: vec![Clause {
                patterns: vec![Expr::Var {
                    name: "L".parse::<Atom>().unwrap(),
                    anno: Anno::new(1),
                }],
                guards: vec![],
                body: vec![lc],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    }
}

fn round_trip_with(module: Module, site: InstrumentSite) -> Module {
    let instr = Instrument {
        bump_call: BumpCall {
            module: "cov".parse::<Atom>().unwrap(),
            function: "bump".parse::<Atom>().unwrap(),
            args_template: BumpArgsTemplate::CounterAdd,
        },
        sites: vec![site],
    };
    let uninstr = Uninstrument {
        bump_call_module: "cov".parse::<Atom>().unwrap(),
        bump_call_function: "bump".parse::<Atom>().unwrap(),
    };
    let instrumented = instr.run(module).unwrap();
    uninstr.run(instrumented).unwrap()
}

#[test]
fn round_trip_comprehension_every_line() {
    let module = comprehension_module();
    let restored = round_trip_with(module.clone(), InstrumentSite::EveryLine);
    assert_eq!(
        module, restored,
        "Uninstrument(Instrument(m)) must equal original for comprehensions (EveryLine)"
    );
}

#[test]
fn round_trip_comprehension_every_branch() {
    let module = comprehension_module();
    let restored = round_trip_with(module.clone(), InstrumentSite::EveryBranch);
    assert_eq!(
        module, restored,
        "Uninstrument(Instrument(m)) must equal original for comprehensions (EveryBranch)"
    );
}

// ---------------------------------------------------------------------------
// Uninstrument descends into the `receive ... after T -> Body` body
// ---------------------------------------------------------------------------

/// Round-trip for a module containing a `receive ... after T -> Body end`
/// expression. Both EveryLine (per-line bump on the after body) and the
/// EveryBranch walker descend into the after-clause body to place bumps.
/// Uninstrument must strip them, or the round-trip contract
/// `Uninstrument(Instrument(m)) == m` is broken.
fn receive_after_module() -> Module {
    // f() ->
    //   receive
    //     msg -> got      % line 3: receive clause body
    //   after
    //     1000 -> timed_out  % line 5: after-clause body
    //   end.
    Module {
        name: "test".parse::<Atom>().unwrap(),
        forms: vec![Form::Function {
            name: "f".parse::<Atom>().unwrap(),
            arity: 0,
            clauses: vec![Clause {
                patterns: vec![],
                guards: vec![],
                body: vec![Expr::Receive {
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
                        timeout: Box::new(Expr::Integer {
                            value: 1000,
                            anno: Anno::new(5),
                        }),
                        body: vec![Expr::Atom {
                            value: "timed_out".parse::<Atom>().unwrap(),
                            anno: Anno::new(5),
                        }],
                        anno: Anno::new(5),
                    }),
                    anno: Anno::new(2),
                }],
                anno: Anno::new(1),
            }],
            anno: Anno::new(1),
        }],
    }
}

#[test]
fn round_trip_receive_after_every_line() {
    let module = receive_after_module();
    let restored = round_trip_with(module.clone(), InstrumentSite::EveryLine);
    assert_eq!(
        module, restored,
        "Uninstrument(Instrument(m)) must equal original for receive-after (EveryLine)"
    );
}

#[test]
fn round_trip_receive_after_every_branch() {
    let module = receive_after_module();
    let restored = round_trip_with(module.clone(), InstrumentSite::EveryBranch);
    assert_eq!(
        module, restored,
        "Uninstrument(Instrument(m)) must equal original for receive-after (EveryBranch)"
    );
}

#[test]
fn round_trip_branch_nested_in_expression_positions() {
    // EveryBranch instruments a branch node nested in ANY expression
    // position (the forward walker is exhaustive). The inverse must
    // mirror that descent: a case inside a match RHS, a tuple element,
    // and a call argument all round-trip to the original tree.
    let inner_case = Expr::Case {
        subject: Box::new(Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(1),
        }),
        clauses: vec![Clause {
            patterns: vec![atom_expr("ok")],
            guards: vec![],
            body: vec![atom_expr("done")],
            anno: Anno::new(1),
        }],
        anno: Anno::new(1),
    };
    let original = simple_module(vec![Expr::Match {
        pattern: Box::new(Expr::Var {
            name: "Y".parse::<Atom>().unwrap(),
            anno: Anno::new(1),
        }),
        expr: Box::new(Expr::Tuple {
            elements: vec![
                inner_case.clone(),
                Expr::Call {
                    callee: Box::new(atom_expr("g")),
                    args: vec![inner_case],
                    anno: Anno::new(1),
                },
            ],
            anno: Anno::new(1),
        }),
        anno: Anno::new(1),
    }]);

    let restored = instrument_uninstrument(original.clone());
    assert_eq!(
        first_body(&restored),
        first_body(&original),
        "deep round trip must restore the original tree exactly"
    );
}

#[test]
fn round_trip_case_subject_nested_branch() {
    // `case (case X of ..) of ..` nests a branch node in the subject, an
    // expression position the forward walkers instrument. The inverse
    // must recurse into the subject or the inner bumps survive.
    let inner = Expr::Case {
        subject: Box::new(Expr::Var {
            name: "X".parse::<Atom>().unwrap(),
            anno: Anno::new(1),
        }),
        clauses: vec![Clause {
            patterns: vec![atom_expr("ok")],
            guards: vec![],
            body: vec![atom_expr("one")],
            anno: Anno::new(1),
        }],
        anno: Anno::new(1),
    };
    let original = simple_module(vec![Expr::Case {
        subject: Box::new(inner.clone()),
        clauses: vec![Clause {
            patterns: vec![atom_expr("one")],
            guards: vec![],
            body: vec![atom_expr("two")],
            anno: Anno::new(1),
        }],
        anno: Anno::new(1),
    }]);

    let restored = instrument_uninstrument(original.clone());
    assert_eq!(
        first_body(&restored),
        first_body(&original),
        "a branch nested in the case subject must round-trip exactly"
    );
}
