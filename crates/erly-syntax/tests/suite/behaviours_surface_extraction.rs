// Unit tests for extract_callback_surface.
//
// Uses hand-constructed Module values (no BEAM bytes, no OTP).

use erly_symbols::Atom;
use erly_syntax::behaviours::{FunRef, FunctionType, extract_callback_surface};
use erly_syntax::erl_ast::{Anno, Form, Module, SpecTarget, TypeConstraint, TypeExpr};

fn any_type() -> TypeExpr {
    TypeExpr::Call {
        module: None,
        name: "any".parse().expect("atom"),
        args: vec![],
        anno: Anno::new(1),
    }
}

fn var_type(name: &str) -> TypeExpr {
    TypeExpr::Var {
        name: a(name),
        anno: Anno::new(1),
    }
}

/// An `is_subtype(X, any())` constraint, the only constraint shape OTP's
/// builder emits.
fn subtype_constraint() -> TypeConstraint {
    TypeConstraint {
        name: a("is_subtype"),
        args: vec![var_type("X"), any_type()],
        anno: Anno::new(1),
    }
}

fn a(s: &str) -> Atom {
    s.parse().expect("valid atom")
}

fn anno() -> Anno {
    Anno::new(1)
}

fn module_with_forms(name: &str, forms: Vec<Form>) -> Module {
    Module {
        name: a(name),
        forms,
    }
}

/// A trivial FunctionType with no args, returning the `any()` type.
fn trivial_function_type() -> FunctionType {
    FunctionType {
        args: vec![],
        result: any_type(),
        constraints: vec![],
        anno: anno(),
    }
}

fn fun_ref(name: &str, arity: u32) -> FunRef {
    FunRef {
        name: a(name),
        arity,
    }
}

// ----------------------------------------------------------------
// Zero callbacks
// ----------------------------------------------------------------

#[test]
fn no_callbacks_returns_empty_surface() {
    let m = module_with_forms("empty_behaviour", vec![]);
    let surface = extract_callback_surface(&m);
    assert_eq!(surface.behaviour.as_str(), "empty_behaviour");
    assert!(surface.callbacks.is_empty());
    assert!(surface.optional.is_empty());
}

// ----------------------------------------------------------------
// Single callback
// ----------------------------------------------------------------

#[test]
fn single_callback_extracted() {
    let m = module_with_forms(
        "minimal_behaviour",
        vec![Form::Spec {
            target: SpecTarget::Callback,
            name: a("init"),
            arity: 1,
            clauses: vec![trivial_function_type()],
            anno: anno(),
        }],
    );
    let surface = extract_callback_surface(&m);
    assert_eq!(surface.callbacks.len(), 1);
    assert_eq!(surface.callbacks[0].name.as_str(), "init");
    assert_eq!(surface.callbacks[0].arity, 1);
    assert_eq!(surface.callbacks[0].clauses.len(), 1);
}

#[test]
fn single_callback_clause_content_preserved() {
    // Scope-doc behavioural guarantee #5: each CallbackDecl carries its
    // full Vec<FunctionType> so consumers needing argument-type,
    // return-type, or constraint information have it without a second
    // pass. The existing tests only assert clause counts; this one pins
    // the actual args/result/constraints values on the extracted clause.
    let input_args = vec![any_type()];
    let input_result = any_type();
    let input_constraint = subtype_constraint();
    let input_anno = Anno::new(42);
    let clause = FunctionType {
        args: input_args.clone(),
        result: input_result.clone(),
        constraints: vec![input_constraint.clone()],
        anno: input_anno.clone(),
    };
    let m = module_with_forms(
        "minimal_behaviour",
        vec![Form::Spec {
            target: SpecTarget::Callback,
            name: a("init"),
            arity: 1,
            clauses: vec![clause],
            anno: anno(),
        }],
    );
    let surface = extract_callback_surface(&m);
    assert_eq!(surface.callbacks.len(), 1);
    let clauses = &surface.callbacks[0].clauses;
    assert_eq!(clauses.len(), 1);
    assert_eq!(clauses[0].args, input_args, "args must round-trip");
    assert_eq!(clauses[0].result, input_result, "result must round-trip");
    assert_eq!(
        clauses[0].constraints,
        vec![input_constraint],
        "constraint content must round-trip"
    );
    assert_eq!(clauses[0].anno, input_anno, "anno must round-trip");
}

#[test]
fn multi_clause_callback_clause_contents_preserved() {
    // Multi-clause callback: each clause reaches the consumer intact and
    // in order -- compared as complete clause values, distinguishable by
    // arity and anno.
    let clause_a = FunctionType {
        args: vec![any_type()],
        result: any_type(),
        constraints: vec![],
        anno: Anno::new(10),
    };
    let clause_b = FunctionType {
        args: vec![any_type(), any_type()],
        result: any_type(),
        constraints: vec![subtype_constraint()],
        anno: Anno::new(20),
    };
    let m = module_with_forms(
        "multi_clause_behaviour",
        vec![Form::Spec {
            target: SpecTarget::Callback,
            name: a("handle"),
            arity: 1,
            clauses: vec![clause_a.clone(), clause_b.clone()],
            anno: anno(),
        }],
    );
    let surface = extract_callback_surface(&m);
    let clauses = &surface.callbacks[0].clauses;
    assert_eq!(clauses.len(), 2);
    assert_eq!(&clauses[0], &clause_a, "clause 0 must round-trip in full");
    assert_eq!(&clauses[1], &clause_b, "clause 1 must round-trip in full");
}

// ----------------------------------------------------------------
// Multiple callbacks -- order preserved
// ----------------------------------------------------------------

#[test]
fn multiple_callbacks_in_source_order() {
    let m = module_with_forms(
        "multi_callback_behaviour",
        vec![
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("init"),
                arity: 1,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("handle_call"),
                arity: 3,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("handle_cast"),
                arity: 2,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
        ],
    );
    let surface = extract_callback_surface(&m);
    assert_eq!(surface.callbacks.len(), 3);
    assert_eq!(surface.callbacks[0].name.as_str(), "init");
    assert_eq!(surface.callbacks[1].name.as_str(), "handle_call");
    assert_eq!(surface.callbacks[2].name.as_str(), "handle_cast");
}

// ----------------------------------------------------------------
// -optional_callbacks absent
// ----------------------------------------------------------------

#[test]
fn no_optional_callbacks_yields_empty_optional() {
    let m = module_with_forms(
        "all_required_behaviour",
        vec![Form::Spec {
            target: SpecTarget::Callback,
            name: a("init"),
            arity: 1,
            clauses: vec![trivial_function_type()],
            anno: anno(),
        }],
    );
    let surface = extract_callback_surface(&m);
    assert!(surface.optional.is_empty());
}

// ----------------------------------------------------------------
// -optional_callbacks present
// ----------------------------------------------------------------

fn optional_callbacks_wild(entries: Vec<FunRef>) -> Form {
    // Encode as a Term::List of {Atom, SmallInteger} tuples, matching the
    // OTP-encoded shape that erly-erl-ast surfaces as WildAttribute.
    use erly_etf::Term;
    let elements: Vec<Term> = entries
        .into_iter()
        .map(|fr| {
            Term::Tuple(vec![
                Term::Atom(fr.name),
                Term::SmallInteger(fr.arity as u8),
            ])
        })
        .collect();
    let value = if elements.is_empty() {
        Term::Nil
    } else {
        Term::List {
            elements,
            tail: Box::new(Term::Nil),
        }
    };
    Form::WildAttribute {
        name: a("optional_callbacks"),
        value,
        anno: anno(),
    }
}

#[test]
fn optional_callbacks_extracted() {
    let m = module_with_forms(
        "gen_server_like",
        vec![
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("init"),
                arity: 1,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("terminate"),
                arity: 2,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            optional_callbacks_wild(vec![fun_ref("terminate", 2)]),
        ],
    );
    let surface = extract_callback_surface(&m);
    assert_eq!(surface.callbacks.len(), 2);
    assert_eq!(surface.optional.len(), 1);
    assert_eq!(surface.optional[0].name.as_str(), "terminate");
    assert_eq!(surface.optional[0].arity, 2);
}

// ----------------------------------------------------------------
// Multiple -optional_callbacks declarations merged
// ----------------------------------------------------------------

#[test]
fn multiple_optional_callbacks_declarations_merged() {
    let m = module_with_forms(
        "multi_optional_behaviour",
        vec![
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("init"),
                arity: 1,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("terminate"),
                arity: 2,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("handle_info"),
                arity: 2,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            optional_callbacks_wild(vec![fun_ref("terminate", 2)]),
            optional_callbacks_wild(vec![fun_ref("handle_info", 2)]),
        ],
    );
    let surface = extract_callback_surface(&m);
    assert_eq!(surface.optional.len(), 2);
    let opt_names: Vec<&str> = surface.optional.iter().map(|fr| fr.name.as_str()).collect();
    assert!(opt_names.contains(&"terminate"));
    assert!(opt_names.contains(&"handle_info"));
}

// ----------------------------------------------------------------
// Malformed -optional_callbacks entries skipped
// ----------------------------------------------------------------

#[test]
fn malformed_optional_callbacks_non_list_skipped() {
    // A non-list value for optional_callbacks is silently ignored.
    use erly_etf::Term;
    let m = module_with_forms(
        "malformed_behaviour",
        vec![
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("init"),
                arity: 1,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            Form::WildAttribute {
                name: a("optional_callbacks"),
                value: Term::Atom(a("not_a_list")),
                anno: anno(),
            },
        ],
    );
    let surface = extract_callback_surface(&m);
    // Should not panic; optional is empty since the value was malformed.
    assert!(surface.optional.is_empty());
    assert_eq!(surface.callbacks.len(), 1);
}

#[test]
fn malformed_optional_callbacks_bad_element_drops_whole_list() {
    // OTP-faithful: `erl_lint:optional_callbacks/3` and
    // `erl_internal:get_optional_callbacks/1` gate on `is_fa_list/1`. Any
    // single bad element causes the whole `-optional_callbacks` attribute
    // to be discarded (`% ignore others`, no warning). The previous
    // per-element-skip behaviour was wrong on two counts (OTP atomically
    // rejects, and OTP does not warn). See
    // OTP `lib/stdlib/src/erl_lint.erl:4278-4285` and `:4301-4303`.
    use erly_etf::Term;
    let m = module_with_forms(
        "partially_malformed_behaviour",
        vec![
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("init"),
                arity: 1,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("terminate"),
                arity: 2,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            Form::WildAttribute {
                name: a("optional_callbacks"),
                // Mix of a valid entry and a bad one.
                value: Term::List {
                    elements: vec![
                        // Valid: {terminate, 2}
                        Term::Tuple(vec![Term::Atom(a("terminate")), Term::SmallInteger(2)]),
                        // Invalid: just an atom, not a tuple
                        Term::Atom(a("not_a_funref")),
                    ],
                    tail: Box::new(Term::Nil),
                },
                anno: anno(),
            },
        ],
    );
    let surface = extract_callback_surface(&m);
    // Atomic drop: the bad element invalidates the whole list.
    assert!(
        surface.optional.is_empty(),
        "expected empty optional set; got {:?}",
        surface.optional
    );
    // Callback declarations are unaffected (they live in separate forms).
    assert_eq!(surface.callbacks.len(), 2);
}

// ----------------------------------------------------------------
// Term::Integer arity in optional_callbacks (arities > 255)
// ----------------------------------------------------------------

#[test]
fn optional_callback_integer_arity_decoded() {
    // Term::Integer (i32) encodes arities that do not fit in a u8.
    // The production path is unlikely (no real OTP callback has arity > 255),
    // but the decode branch exists and must be exercised.
    use erly_etf::Term;
    let m = module_with_forms(
        "large_arity_behaviour",
        vec![
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("init"),
                arity: 1,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("big_arity"),
                arity: 300,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            Form::WildAttribute {
                name: a("optional_callbacks"),
                value: Term::List {
                    elements: vec![Term::Tuple(vec![
                        Term::Atom(a("big_arity")),
                        Term::Integer(300),
                    ])],
                    tail: Box::new(Term::Nil),
                },
                anno: anno(),
            },
        ],
    );
    let surface = extract_callback_surface(&m);
    assert_eq!(surface.optional.len(), 1);
    assert_eq!(surface.optional[0].name.as_str(), "big_arity");
    assert_eq!(surface.optional[0].arity, 300);
}

// ----------------------------------------------------------------
// Unexpected wild attributes are harmlessly skipped
// ----------------------------------------------------------------

#[test]
fn unexpected_wild_attribute_skipped() {
    // OTP 27+ gen_server includes -deprecated_callback/1.
    // Any wild attribute that is not "optional_callbacks" must be ignored.
    use erly_etf::Term;
    let m = module_with_forms(
        "otp27_like_behaviour",
        vec![
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("init"),
                arity: 1,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            // -deprecated_callback({format_status, 2, "use format_status/1 instead"})
            Form::WildAttribute {
                name: a("deprecated_callback"),
                value: Term::Tuple(vec![
                    Term::Atom(a("format_status")),
                    Term::SmallInteger(2),
                    Term::Atom(a("use format_status/1 instead")),
                ]),
                anno: anno(),
            },
            Form::Spec {
                target: SpecTarget::Callback,
                name: a("terminate"),
                arity: 2,
                clauses: vec![trivial_function_type()],
                anno: anno(),
            },
            Form::WildAttribute {
                name: a("optional_callbacks"),
                value: Term::List {
                    elements: vec![Term::Tuple(vec![
                        Term::Atom(a("terminate")),
                        Term::SmallInteger(2),
                    ])],
                    tail: Box::new(Term::Nil),
                },
                anno: anno(),
            },
        ],
    );
    let surface = extract_callback_surface(&m);
    // The deprecated_callback attribute must not affect the surface.
    assert_eq!(surface.callbacks.len(), 2, "both callbacks extracted");
    assert_eq!(surface.optional.len(), 1, "only terminate/2 is optional");
    assert_eq!(surface.optional[0].name.as_str(), "terminate");
}

// ----------------------------------------------------------------
// Non-callback Spec forms are not treated as callbacks
// ----------------------------------------------------------------

#[test]
fn local_spec_not_treated_as_callback() {
    let m = module_with_forms(
        "spec_only_module",
        vec![Form::Spec {
            target: SpecTarget::Local,
            name: a("my_function"),
            arity: 0,
            clauses: vec![trivial_function_type()],
            anno: anno(),
        }],
    );
    let surface = extract_callback_surface(&m);
    assert!(
        surface.callbacks.is_empty(),
        "local -spec is not a callback"
    );
}
