// Unit tests for the complex-form shapes: Function, Record,
// Type/Opaque/Nominal, Spec/Callback, plus the native record export form.
//
// Each test hand-assembles an absform-shaped Term and asserts the
// parsed Form or ParseError variant.  No I/O; no compiled BEAM bytes.

use erly_etf::Term;
use erly_symbols::Atom;
use erly_syntax::erl_ast::{
    Anno, Expr, Form, ParseError, SpecTarget, TermDescription, TypeExpr, TypeKind, parse_form,
};

// ---------------------------------------------------------------------------
// Construction helpers
// ---------------------------------------------------------------------------

fn term_atom(s: &str) -> Term {
    Term::Atom(Atom::known(s))
}

fn small_int(n: u8) -> Term {
    Term::SmallInteger(n)
}

fn tuple(elems: Vec<Term>) -> Term {
    Term::Tuple(elems)
}

fn list(elems: Vec<Term>) -> Term {
    Term::List {
        elements: elems,
        tail: Box::new(Term::Nil),
    }
}

fn nil() -> Term {
    Term::Nil
}

fn anno(line: u8) -> Term {
    small_int(line)
}

/// Build `{attribute, Anno, AttrName, Value}`.
fn attribute(a: Term, attr: &str, value: Term) -> Term {
    tuple(vec![term_atom("attribute"), a, term_atom(attr), value])
}

/// Build `{atom, Anno, Name}` -- the atom-expr shape used inside record field decls.
fn atom_expr(name: &str) -> Term {
    tuple(vec![term_atom("atom"), anno(0), term_atom(name)])
}

/// Build `{var, Anno, Name}` -- type-var shape.
fn var_term(name: &str) -> Term {
    tuple(vec![term_atom("var"), anno(0), term_atom(name)])
}

/// Build `{integer, Anno, N}` -- integer-expr shape.
fn integer_expr(n: u8) -> Term {
    tuple(vec![term_atom("integer"), anno(0), small_int(n)])
}

/// Build a minimal `{clause, Anno, [], [], [Body]}` clause.
fn simple_clause(body: Term) -> Term {
    tuple(vec![
        term_atom("clause"),
        anno(1),
        nil(),
        nil(),
        list(vec![body]),
    ])
}

/// Build `{type, Anno, any, []}` -- the `any()` built-in type.
fn type_any() -> Term {
    tuple(vec![term_atom("type"), anno(0), term_atom("any"), nil()])
}

/// Build `{type, Anno, 'fun', [{type, Anno, product, [ArgTypes...]}, ResultType]}`.
fn fun_type(arg_types: Vec<Term>, result: Term) -> Term {
    let product = tuple(vec![
        term_atom("type"),
        anno(0),
        term_atom("product"),
        list(arg_types),
    ]);
    tuple(vec![
        term_atom("type"),
        anno(0),
        term_atom("fun"),
        list(vec![product, result]),
    ])
}

// ---------------------------------------------------------------------------
// Function form tests
// ---------------------------------------------------------------------------

#[test]
fn function_form_one_clause() {
    // {function, 1, foo, 0, [{clause, 1, [], [], [{atom, 0, ok}]}]}
    let body_expr = atom_expr("ok");
    let clause = simple_clause(body_expr);
    let term = tuple(vec![
        term_atom("function"),
        anno(1),
        term_atom("foo"),
        small_int(0),
        list(vec![clause]),
    ]);
    let form = parse_form(term).unwrap();
    match form {
        Form::Function {
            name,
            arity,
            clauses,
            anno: a,
        } => {
            assert_eq!(name, Atom::known("foo"));
            assert_eq!(arity, 0);
            assert_eq!(clauses.len(), 1);
            assert_eq!(a, Anno::new(1));
        }
        other => panic!("expected Function, got {other:?}"),
    }
}

#[test]
fn function_form_multiple_clauses() {
    // {function, 2, bar, 1, [Clause1, Clause2]}: each clause head
    // binds the declared arity's one pattern.
    let var_pattern = tuple(vec![term_atom("var"), anno(1), term_atom("A")]);
    let clause1 = tuple(vec![
        term_atom("clause"),
        anno(1),
        list(vec![var_pattern.clone()]),
        nil(),
        list(vec![atom_expr("one")]),
    ]);
    let clause2 = tuple(vec![
        term_atom("clause"),
        anno(2),
        list(vec![var_pattern]),
        nil(),
        list(vec![atom_expr("two")]),
    ]);
    let term = tuple(vec![
        term_atom("function"),
        anno(2),
        term_atom("bar"),
        small_int(1),
        list(vec![clause1, clause2]),
    ]);
    let form = parse_form(term).unwrap();
    match form {
        Form::Function { clauses, .. } => assert_eq!(clauses.len(), 2),
        other => panic!("expected Function, got {other:?}"),
    }
}

#[test]
fn function_form_non_list_clauses_error() {
    // {function, 1, foo, 0, bad_atom}  -- clauses field is an atom, not a list.
    let term = tuple(vec![
        term_atom("function"),
        anno(1),
        term_atom("foo"),
        small_int(0),
        term_atom("bad_clauses"),
    ]);
    match parse_form(term) {
        Err(ParseError::ExpectedList { .. }) => {}
        other => panic!("expected ExpectedList, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Record form tests
// ---------------------------------------------------------------------------

#[test]
fn export_record_form() {
    let term = attribute(anno(1), "export_record", list(vec![term_atom("point")]));
    let form = parse_form(term).unwrap();
    match form {
        Form::ExportRecord { entries, anno: a } => {
            assert_eq!(entries, vec![Atom::known("point")]);
            assert_eq!(a, Anno::new(1));
        }
        other => panic!("expected ExportRecord, got {other:?}"),
    }
}

#[test]
fn record_form_no_fields() {
    // {attribute, 1, record, {point, []}}
    let value = tuple(vec![term_atom("point"), nil()]);
    let term = attribute(anno(1), "record", value);
    let form = parse_form(term).unwrap();
    match form {
        Form::Record {
            name,
            fields,
            anno: a,
        } => {
            assert_eq!(name, Atom::known("point"));
            assert!(fields.is_empty());
            assert_eq!(a, Anno::new(1));
        }
        other => panic!("expected Record, got {other:?}"),
    }
}

#[test]
fn record_form_field_with_default() {
    // {attribute, 1, record, {point, [{record_field, 1, {atom, 0, x}, {integer, 0, 0}}]}}
    let field = tuple(vec![
        term_atom("record_field"),
        anno(1),
        atom_expr("x"),
        integer_expr(0),
    ]);
    let value = tuple(vec![term_atom("point"), list(vec![field])]);
    let term = attribute(anno(1), "record", value);
    let form = parse_form(term).unwrap();
    match form {
        Form::Record { name, fields, .. } => {
            assert_eq!(name, Atom::known("point"));
            assert_eq!(fields.len(), 1);
            assert_eq!(fields[0].name, Atom::known("x"));
            let default = fields[0].default.as_ref().expect("default present");
            assert_eq!(
                default.value,
                Expr::Integer {
                    value: 0,
                    anno: Anno::new(0),
                },
                "the declared default value must round-trip"
            );
            assert!(fields[0].field_type.is_none());
        }
        other => panic!("expected Record, got {other:?}"),
    }
}

#[test]
fn record_form_field_with_type_only() {
    // {attribute, 1, record, {point, [
    //   {typed_record_field,
    //     {record_field, 1, {atom, 0, x}},
    //     {type, 0, any, []}}]}}
    let inner_field = tuple(vec![term_atom("record_field"), anno(1), atom_expr("x")]);
    let typed = tuple(vec![
        term_atom("typed_record_field"),
        inner_field,
        type_any(),
    ]);
    let value = tuple(vec![term_atom("point"), list(vec![typed])]);
    let term = attribute(anno(1), "record", value);
    let form = parse_form(term).unwrap();
    match form {
        Form::Record { fields, .. } => {
            assert_eq!(fields.len(), 1);
            assert!(fields[0].default.is_none());
            assert_eq!(
                fields[0].field_type.as_ref().expect("type present"),
                &TypeExpr::Call {
                    module: None,
                    name: Atom::known("any"),
                    args: vec![],
                    anno: Anno::new(0),
                },
                "the declared field type must round-trip"
            );
        }
        other => panic!("expected Record, got {other:?}"),
    }
}

#[test]
fn record_form_field_with_default_and_type() {
    // typed_record_field wrapping a record_field that has a default.
    let inner_field = tuple(vec![
        term_atom("record_field"),
        anno(1),
        atom_expr("y"),
        integer_expr(42),
    ]);
    let typed = tuple(vec![
        term_atom("typed_record_field"),
        inner_field,
        type_any(),
    ]);
    let value = tuple(vec![term_atom("point"), list(vec![typed])]);
    let term = attribute(anno(1), "record", value);
    let form = parse_form(term).unwrap();
    match form {
        Form::Record { fields, .. } => {
            let default = fields[0].default.as_ref().expect("default present");
            assert_eq!(
                default.value,
                Expr::Integer {
                    value: 42,
                    anno: Anno::new(0),
                }
            );
            assert_eq!(
                fields[0].field_type.as_ref().expect("type present"),
                &TypeExpr::Call {
                    module: None,
                    name: Atom::known("any"),
                    args: vec![],
                    anno: Anno::new(0),
                },
            );
        }
        other => panic!("expected Record, got {other:?}"),
    }
}

#[test]
fn record_form_non_tuple_field_error() {
    // Field is an atom instead of a tuple.
    let value = tuple(vec![term_atom("bad"), list(vec![term_atom("not_a_tuple")])]);
    let term = attribute(anno(1), "record", value);
    match parse_form(term) {
        Err(ParseError::ExpectedTuple { .. }) => {}
        other => panic!("expected ExpectedTuple for bad field, got {other:?}"),
    }
}

#[test]
fn record_field_named_var_reports_expected_wildcard() {
    // A `{var, ANNO, Name}` with a concrete name in the field-name slot
    // must be reported as the wildcard-variable diagnostic, not as an
    // unknown form tag carrying the variable name.
    let field = tuple(vec![term_atom("record_field"), anno(1), var_term("X")]);
    let value = tuple(vec![term_atom("r"), list(vec![field])]);
    let term = attribute(anno(1), "record", value);
    let err = parse_form(term).expect_err("a named var is not a field name");
    let message = err.to_string();
    match err {
        ParseError::ExpectedWildcard { got } => {
            assert_eq!(got, Atom::known("X"));
            assert!(
                message.contains("wildcard variable `_`") && message.contains("`X`"),
                "diagnostic must name the expected wildcard and the variable: {message}"
            );
        }
        other => panic!("expected ExpectedWildcard, got {other:?}"),
    }
}

#[test]
fn record_expr_non_shape_name_reports_expected_record_name() {
    // A record-name slot carrying a term outside the atom / {Module,
    // Name} / [] shapes must be reported as the record-name diagnostic
    // naming the rejected shape. The slot is reached through a record
    // expression in a function body.
    let record_expr = tuple(vec![term_atom("record"), anno(1), small_int(7), nil()]);
    let fn_form = tuple(vec![
        term_atom("function"),
        anno(1),
        term_atom("f"),
        small_int(0),
        list(vec![tuple(vec![
            term_atom("clause"),
            anno(1),
            list(vec![]),
            list(vec![]),
            list(vec![record_expr]),
        ])]),
    ]);
    let err = parse_form(fn_form).expect_err("an integer is not a record name");
    let message = err.to_string();
    match err {
        ParseError::ExpectedRecordName { got } => {
            assert_eq!(got, TermDescription::Integer);
            assert!(
                message.contains("record name") && message.contains("integer"),
                "diagnostic must name the accepted shapes and the rejection: {message}"
            );
        }
        other => panic!("expected ExpectedRecordName, got {other:?}"),
    }
}

// parse_record_field_inner error paths
//
// The inner record_field shape (inside typed_record_field) takes a different
// code path to the outer field dispatch: it calls parse_record_field_inner
// directly with the inner term.  A non-tuple inner term should produce
// ExpectedTuple, not WrongArity{got: 0}.

#[test]
fn record_field_inner_non_tuple_gives_expected_tuple() {
    // Build {typed_record_field, <atom>, <type>} where the inner shape is a
    // bare atom instead of a record_field tuple.  parse_record_field_inner
    // must return ExpectedTuple, not WrongArity{got: 0, ..}.
    let inner = term_atom("not_a_record_field");
    let typed = tuple(vec![term_atom("typed_record_field"), inner, type_any()]);
    let value = tuple(vec![term_atom("r"), list(vec![typed])]);
    let term = attribute(anno(1), "record", value);
    match parse_form(term) {
        Err(ParseError::ExpectedTuple { .. }) => {}
        Err(ParseError::WrongArity { got: 0, .. }) => {
            panic!(
                "got fabricated WrongArity{{got: 0}} for non-tuple input; expected ExpectedTuple"
            )
        }
        other => panic!("expected ExpectedTuple, got {other:?}"),
    }
}

#[test]
fn record_field_inner_tuple_wrong_arity_gives_wrong_arity() {
    // A tuple with 2 elements (record_field + anno, missing name) should
    // still produce WrongArity -- that path is for actual tuples with the
    // wrong number of elements.
    let inner = tuple(vec![term_atom("record_field"), anno(1)]);
    let typed = tuple(vec![term_atom("typed_record_field"), inner, type_any()]);
    let value = tuple(vec![term_atom("r"), list(vec![typed])]);
    let term = attribute(anno(1), "record", value);
    match parse_form(term) {
        Err(ParseError::WrongArity {
            expected: 3,
            expected_alt: None,
            got: 2,
            form: "record_field",
        }) => {}
        other => panic!("expected WrongArity{{3, 2, record_field}}, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Type / Opaque form tests
// ---------------------------------------------------------------------------

#[test]
fn type_form_no_params() {
    // {attribute, 1, type, {mytype, {type, 0, any, []}, []}}
    let value = tuple(vec![term_atom("mytype"), type_any(), nil()]);
    let term = attribute(anno(1), "type", value);
    let form = parse_form(term).unwrap();
    match form {
        Form::Type {
            kind,
            name,
            params,
            body,
            anno: a,
        } => {
            assert_eq!(kind, TypeKind::Type);
            assert_eq!(name, Atom::known("mytype"));
            assert!(params.is_empty());
            assert_eq!(a, Anno::new(1));
            // body is TypeExpr::Call { name: "any", args: [] }
            match body {
                TypeExpr::Call {
                    module: None,
                    name: n,
                    args,
                    ..
                } => {
                    assert_eq!(n, Atom::known("any"));
                    assert!(args.is_empty());
                }
                other => panic!("expected TypeExpr::Call(any), got {other:?}"),
            }
        }
        other => panic!("expected Type, got {other:?}"),
    }
}

#[test]
fn opaque_form_with_param() {
    // {attribute, 1, opaque, {myopaque, {var, 0, 'T'}, [{var, 0, 'T'}]}}
    let body = var_term("T");
    let params = list(vec![var_term("T")]);
    let value = tuple(vec![term_atom("myopaque"), body, params]);
    let term = attribute(anno(1), "opaque", value);
    let form = parse_form(term).unwrap();
    match form {
        Form::Type { kind, params, .. } => {
            assert_eq!(kind, TypeKind::Opaque);
            assert_eq!(params.len(), 1);
            assert_eq!(params[0].name, Atom::known("T"));
        }
        other => panic!("expected Type(Opaque), got {other:?}"),
    }
}

#[test]
fn nominal_form_with_param() {
    // OTP 28+: {attribute, 1, nominal, {mynominal, {var, 0, 'T'}, [{var, 0, 'T'}]}}
    // Same abstract-format shape as type/opaque; distinguished only by the
    // attribute atom.
    let body = var_term("T");
    let params = list(vec![var_term("T")]);
    let value = tuple(vec![term_atom("mynominal"), body, params]);
    let term = attribute(anno(1), "nominal", value);
    let form = parse_form(term).unwrap();
    match form {
        Form::Type {
            kind, name, params, ..
        } => {
            assert_eq!(kind, TypeKind::Nominal);
            assert_eq!(name, Atom::known("mynominal"));
            assert_eq!(params.len(), 1);
            assert_eq!(params[0].name, Atom::known("T"));
        }
        other => panic!("expected Type(Nominal), got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Spec / Callback form tests
// ---------------------------------------------------------------------------

#[test]
fn local_spec_form() {
    // {attribute, 1, spec, {{foo, 0}, [FunType]}}
    // FunType = {type, 0, 'fun', [{type, 0, product, []}, {type, 0, any, []}]}
    let ft = fun_type(vec![], type_any());
    let name_spec = tuple(vec![term_atom("foo"), small_int(0)]);
    let value = tuple(vec![name_spec, list(vec![ft])]);
    let term = attribute(anno(1), "spec", value);
    let form = parse_form(term).unwrap();
    match form {
        Form::Spec {
            target,
            name,
            arity,
            clauses,
            ..
        } => {
            assert_eq!(target, SpecTarget::Local);
            assert_eq!(name, Atom::known("foo"));
            assert_eq!(arity, 0);
            assert_eq!(clauses.len(), 1);
        }
        other => panic!("expected Spec, got {other:?}"),
    }
}

#[test]
fn multi_clause_spec_form() {
    // Two fun-type clauses, separated by `;` in source. The clauses share
    // one arity but carry distinct result types, so the assertion pins
    // their retained order by result, not just the count.
    let ft1 = fun_type(vec![var_term("T")], type_any());
    let ft2 = fun_type(vec![var_term("T")], var_term("T"));
    let name_spec = tuple(vec![term_atom("bar"), small_int(1)]);
    let value = tuple(vec![name_spec, list(vec![ft1, ft2])]);
    let term = attribute(anno(1), "spec", value);
    let form = parse_form(term).unwrap();
    match form {
        Form::Spec {
            name,
            arity,
            clauses,
            ..
        } => {
            assert_eq!(name, Atom::known("bar"));
            assert_eq!(arity, 1, "the declared arity must match the clause shape");
            assert_eq!(clauses.len(), 2);
            assert_eq!(
                clauses[0].result,
                TypeExpr::Call {
                    module: None,
                    name: Atom::known("any"),
                    args: vec![],
                    anno: Anno::new(0),
                },
                "clause 0 must be the any()-result clause"
            );
            assert_eq!(
                clauses[1].result,
                TypeExpr::Var {
                    name: Atom::known("T"),
                    anno: Anno::new(0),
                },
                "clause 1 must be the T-result clause"
            );
        }
        other => panic!("expected Spec, got {other:?}"),
    }
}

#[test]
fn bounded_spec_form() {
    // {attribute, 1, spec, {{id, 1}, [BoundedFun]}}
    // BoundedFun = {type, 0, bounded_fun, [Fun, [Constraint]]}
    // Fun = {type, 0, 'fun', [{type, 0, product, [{var, 0, 'X'}]}, {var, 0, 'X'}]}
    // Constraint = {type, 0, constraint, [{atom, 0, is_subtype}, [{var, 0, 'X'}, {type, 0, any, []}]]}
    let x_var = var_term("X");
    let fun_body = fun_type(vec![var_term("X")], var_term("X"));
    let constraint = tuple(vec![
        term_atom("type"),
        anno(0),
        term_atom("constraint"),
        list(vec![
            // [{atom, 0, is_subtype}, [{var, 0, X}, {type, 0, any, []}]]
            tuple(vec![term_atom("atom"), anno(0), term_atom("is_subtype")]),
            list(vec![x_var, type_any()]),
        ]),
    ]);
    let bounded = tuple(vec![
        term_atom("type"),
        anno(0),
        term_atom("bounded_fun"),
        list(vec![fun_body, list(vec![constraint])]),
    ]);
    let name_spec = tuple(vec![term_atom("id"), small_int(1)]);
    let value = tuple(vec![name_spec, list(vec![bounded])]);
    let term = attribute(anno(1), "spec", value);
    let form = parse_form(term).unwrap();
    match form {
        Form::Spec { clauses, .. } => {
            assert_eq!(clauses.len(), 1);
            assert_eq!(clauses[0].constraints.len(), 1);
        }
        other => panic!("expected Spec, got {other:?}"),
    }
}

#[test]
fn remote_spec_form() {
    // {attribute, 1, spec, {{mymod, foo, 0}, [FunType]}}
    let ft = fun_type(vec![], type_any());
    let name_spec = tuple(vec![term_atom("mymod"), term_atom("foo"), small_int(0)]);
    let value = tuple(vec![name_spec, list(vec![ft])]);
    let term = attribute(anno(1), "spec", value);
    let form = parse_form(term).unwrap();
    match form {
        Form::Spec {
            target,
            name,
            arity,
            ..
        } => {
            assert_eq!(
                target,
                SpecTarget::Remote {
                    module: Atom::known("mymod")
                }
            );
            assert_eq!(name, Atom::known("foo"));
            assert_eq!(arity, 0);
        }
        other => panic!("expected Spec(Remote), got {other:?}"),
    }
}

#[test]
fn callback_form() {
    // {attribute, 1, callback, {{init, 1}, [FunType]}}
    let ft = fun_type(vec![type_any()], type_any());
    let name_spec = tuple(vec![term_atom("init"), small_int(1)]);
    let value = tuple(vec![name_spec, list(vec![ft])]);
    let term = attribute(anno(1), "callback", value);
    let form = parse_form(term).unwrap();
    match form {
        Form::Spec {
            target,
            name,
            arity,
            ..
        } => {
            assert_eq!(target, SpecTarget::Callback);
            assert_eq!(name, Atom::known("init"));
            assert_eq!(arity, 1);
        }
        other => panic!("expected Spec(Callback), got {other:?}"),
    }
}

#[test]
fn callback_with_remote_name_spec_error() {
    // {attribute, 1, callback, {{mod, name, 1}, [FunType]}} -- 3-tuple not valid for callback.
    let ft = fun_type(vec![], type_any());
    let name_spec = tuple(vec![term_atom("mod"), term_atom("name"), small_int(1)]);
    let value = tuple(vec![name_spec, list(vec![ft])]);
    let term = attribute(anno(1), "callback", value);
    match parse_form(term) {
        Err(ParseError::WrongArity {
            expected: 2,
            expected_alt: None,
            got: 3,
            form: "callback_name_spec",
        }) => {}
        other => panic!("expected WrongArity for remote callback, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// Negative-path: malformed spec name-spec arity
// ---------------------------------------------------------------------------

#[test]
fn spec_name_spec_wrong_arity_error() {
    // {attribute, 1, spec, {{foo}, [FunType]}} -- 1-element name-spec tuple.
    let ft = fun_type(vec![], type_any());
    let name_spec = tuple(vec![term_atom("foo")]);
    let value = tuple(vec![name_spec, list(vec![ft])]);
    let term = attribute(anno(1), "spec", value);
    match parse_form(term) {
        Err(err @ ParseError::WrongArity { .. }) => {
            assert_eq!(
                err.to_string(),
                "spec_name: expected arity 2 or 3, got 1",
                "the width diagnostic must name both accepted spec name shapes"
            );
        }
        other => panic!("expected WrongArity for 1-element spec name_spec, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// parse_forms: module with all form families assembled and classified
// ---------------------------------------------------------------------------

#[test]
fn parse_forms_with_complex_forms() {
    use erly_syntax::erl_ast::parse_forms;

    // Assemble a minimal module form list:
    //   {attribute, 1, module, testmod}
    //   {attribute, 2, record, {point, []}}
    //   {attribute, 3, type, {mytype, {type,0,any,[]}, []}}
    //   {attribute, 4, spec, {{foo, 0}, [FunType]}}
    //   {function, 5, foo, 0, [{clause, 5, [], [], [{atom, 0, ok}]}]}
    //   {eof, 6}
    let mod_form = attribute(anno(1), "module", term_atom("testmod"));
    let rec_form = attribute(anno(2), "record", tuple(vec![term_atom("point"), nil()]));
    let type_form = attribute(
        anno(3),
        "type",
        tuple(vec![term_atom("mytype"), type_any(), nil()]),
    );
    let spec_form = attribute(
        anno(4),
        "spec",
        tuple(vec![
            tuple(vec![term_atom("foo"), small_int(0)]),
            list(vec![fun_type(vec![], type_any())]),
        ]),
    );
    let fn_form = tuple(vec![
        term_atom("function"),
        anno(5),
        term_atom("foo"),
        small_int(0),
        list(vec![simple_clause(atom_expr("ok"))]),
    ]);
    let eof_form = tuple(vec![term_atom("eof"), anno(6)]);
    let forms = list(vec![
        mod_form, rec_form, type_form, spec_form, fn_form, eof_form,
    ]);

    let module = parse_forms(forms).unwrap();
    assert_eq!(module.name, Atom::known("testmod"));
    assert_eq!(module.forms.len(), 6);
    assert!(matches!(module.forms[1], Form::Record { .. }));
    assert!(matches!(module.forms[2], Form::Type { .. }));
    assert!(matches!(module.forms[3], Form::Spec { .. }));
    assert!(matches!(module.forms[4], Form::Function { .. }));
}
