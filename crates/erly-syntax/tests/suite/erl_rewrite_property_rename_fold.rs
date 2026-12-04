// Property-style tests for the RenameModule / RenameFunction / ConstantFold
// passes.
//
// No proptest framework -- plain #[test] asserting invariants on a set of
// hand-crafted modules that cover the interesting shapes (matching the
// style of tests/property.rs).
//
// Properties tested:
//   RenameModule
//     - the -module attribute and Module.name are rewritten;
//     - a self-qualified call `old:f()` becomes `new:f()`;
//     - a fun ref `fun old:f/0` becomes `fun new:f/0`;
//     - a *data-position* atom equal to `old` is NOT rewritten;
//     - round-trip: rename(old->new) then rename(new->old) is identity.
//   RenameFunction
//     - definition, export, spec, local call, self-remote call, and fun
//       ref are all rewritten;
//     - a call of the same name but different arity is NOT rewritten;
//     - a rename whose target collides errors with RenameConflict;
//     - a rename of an undefined function is a no-op;
//     - round-trip: rename(f->g) then rename(g->f) is identity.
//   ConstantFold
//     - `case true of true -> B; ... end` folds to B;
//     - a non-literal subject is left unchanged;
//     - a binding-variable first clause is left unchanged;
//     - composed with DesugarBooleanOps, `true andalso X` folds to X;
//     - fold is idempotent.

use erly_etf::Term;
use erly_symbols::Atom;
use erly_syntax::erl_ast::{
    Anno, BinOpKind, Clause, Expr, Form, FunRef, Module, RecordFieldDecl, RecordFieldInit,
    RecordFieldInitName, SpecTarget,
};
use erly_syntax::erl_rewrite::{
    ConstantFold, DesugarBooleanOps, Pass, RenameFunction, RenameModule, RewriteError, run_passes,
};

// ---------------------------------------------------------------------------
// Builders
// ---------------------------------------------------------------------------

fn atom(s: &str) -> Atom {
    s.parse::<Atom>().unwrap()
}

fn atom_expr(s: &str) -> Expr {
    Expr::Atom {
        value: atom(s),
        anno: Anno::new(1),
    }
}

fn int_expr(v: i64) -> Expr {
    Expr::Integer {
        value: v,
        anno: Anno::new(1),
    }
}

fn var_expr(s: &str) -> Expr {
    Expr::Var {
        name: atom(s),
        anno: Anno::new(1),
    }
}

fn char_expr(v: u32) -> Expr {
    Expr::Char {
        value: v,
        anno: Anno::new(1),
    }
}

fn float_expr(v: f64) -> Expr {
    Expr::Float {
        value: erly_etf::EtfFloat::try_from(v).expect("finite float"),
        anno: Anno::new(1),
    }
}

/// `Module:Function(Args)`.
fn remote_call(module: &str, function: &str, args: Vec<Expr>) -> Expr {
    Expr::Call {
        callee: Box::new(Expr::Remote {
            module: Box::new(atom_expr(module)),
            function: Box::new(atom_expr(function)),
            anno: Anno::new(1),
        }),
        args,
        anno: Anno::new(1),
    }
}

/// `Function(Args)` (unqualified local call).
fn local_call(function: &str, args: Vec<Expr>) -> Expr {
    Expr::Call {
        callee: Box::new(atom_expr(function)),
        args,
        anno: Anno::new(1),
    }
}

/// `fun Module:Function/Arity` (module None => `fun Function/Arity`).
fn fun_ref(module: Option<&str>, function: &str, arity: i64) -> Expr {
    Expr::LocalFun {
        module: module.map(|m| Box::new(atom_expr(m))),
        name: Box::new(atom_expr(function)),
        arity: Box::new(int_expr(arity)),
        anno: Anno::new(1),
    }
}

fn function_form(name: &str, arity: u32, body: Vec<Expr>) -> Form {
    Form::Function {
        name: atom(name),
        arity,
        clauses: vec![Clause {
            patterns: (0..arity).map(|i| var_expr(&format!("A{i}"))).collect(),
            guards: vec![],
            body,
            anno: Anno::new(1),
        }],
        anno: Anno::new(1),
    }
}

// ---------------------------------------------------------------------------
// RenameModule
// ---------------------------------------------------------------------------

fn rename_module_fixture() -> Module {
    Module {
        name: atom("old"),
        forms: vec![
            Form::Module {
                name: atom("old"),
                anno: Anno::new(1),
            },
            function_form(
                "f",
                0,
                vec![
                    // self-qualified call: old:f()
                    remote_call("old", "f", vec![]),
                    // fun ref: fun old:f/0
                    fun_ref(Some("old"), "f", 0),
                    // data-position atom `old` -- must NOT be rewritten
                    Expr::Tuple {
                        elements: vec![atom_expr("tag"), atom_expr("old")],
                        anno: Anno::new(1),
                    },
                ],
            ),
        ],
    }
}

#[test]
fn rename_module_rewrites_attribute_and_module_positions() {
    let m = rename_module_fixture();
    let out = RenameModule {
        from: atom("old"),
        to: atom("new"),
    }
    .run(m)
    .unwrap();

    assert_eq!(out.name, atom("new"), "Module.name renamed");

    let Form::Module { name, .. } = &out.forms[0] else {
        panic!("expected -module form");
    };
    assert_eq!(*name, atom("new"), "-module attribute renamed");

    let Form::Function { clauses, .. } = &out.forms[1] else {
        panic!("expected function form");
    };
    let body = &clauses[0].body;

    // old:f() -> new:f()
    match &body[0] {
        Expr::Call { callee, .. } => match callee.as_ref() {
            Expr::Remote { module, .. } => {
                assert!(
                    matches!(module.as_ref(), Expr::Atom { value, .. } if *value == atom("new")),
                    "self-qualified call module renamed"
                );
            }
            _ => panic!("expected remote callee"),
        },
        _ => panic!("expected call"),
    }

    // fun old:f/0 -> fun new:f/0
    match &body[1] {
        Expr::LocalFun { module, .. } => {
            let m = module.as_ref().expect("module present");
            assert!(
                matches!(m.as_ref(), Expr::Atom { value, .. } if *value == atom("new")),
                "fun-ref module renamed"
            );
        }
        _ => panic!("expected fun ref"),
    }

    // data-position atom `old` untouched.
    match &body[2] {
        Expr::Tuple { elements, .. } => {
            assert!(
                matches!(&elements[1], Expr::Atom { value, .. } if *value == atom("old")),
                "data-position atom `old` must NOT be rewritten"
            );
        }
        _ => panic!("expected tuple"),
    }
}

#[test]
fn rename_module_rewrites_self_call_in_record_field_default() {
    // A `from:f()` self-call inside a `-record` field default is a
    // module-position reference the same way a body call is; the rename
    // must reach it.
    let m = Module {
        name: atom("old"),
        forms: vec![
            Form::Module {
                name: atom("old"),
                anno: Anno::new(1),
            },
            Form::Record {
                name: atom("r"),
                fields: vec![RecordFieldDecl {
                    name: atom("f"),
                    default: Some(RecordFieldInit {
                        name: RecordFieldInitName::Named(atom("f")),
                        value: remote_call("old", "helper", vec![]),
                        anno: Anno::new(2),
                    }),
                    field_type: None,
                    anno: Anno::new(2),
                }],
                anno: Anno::new(2),
            },
        ],
    };
    let out = RenameModule {
        from: atom("old"),
        to: atom("new"),
    }
    .run(m)
    .unwrap();

    let Form::Record { fields, .. } = &out.forms[1] else {
        panic!("expected record form");
    };
    let default = fields[0].default.as_ref().expect("default present");
    match &default.value {
        Expr::Call { callee, .. } => match callee.as_ref() {
            Expr::Remote { module, .. } => {
                assert!(
                    matches!(module.as_ref(), Expr::Atom { value, .. } if *value == atom("new")),
                    "record-default self-call module renamed; got {module:?}"
                );
            }
            _ => panic!("expected remote callee"),
        },
        other => panic!("expected call in record default, got {other:?}"),
    }
}

#[test]
fn rename_module_round_trips() {
    let m = rename_module_fixture();
    let forward = RenameModule {
        from: atom("old"),
        to: atom("new"),
    }
    .run(m.clone())
    .unwrap();
    let back = RenameModule {
        from: atom("new"),
        to: atom("old"),
    }
    .run(forward)
    .unwrap();
    assert_eq!(
        m, back,
        "rename(old->new) then rename(new->old) is identity"
    );
}

#[test]
fn rename_module_same_name_is_noop() {
    let m = rename_module_fixture();
    let out = RenameModule {
        from: atom("old"),
        to: atom("old"),
    }
    .run(m.clone())
    .unwrap();
    assert_eq!(m, out);
}

// ---------------------------------------------------------------------------
// RenameFunction
// ---------------------------------------------------------------------------

fn rename_function_fixture() -> Module {
    Module {
        name: atom("m"),
        forms: vec![
            Form::Module {
                name: atom("m"),
                anno: Anno::new(1),
            },
            Form::Export {
                entries: vec![
                    FunRef {
                        name: atom("f"),
                        arity: 1,
                    },
                    // same name, different arity -- must NOT be renamed.
                    FunRef {
                        name: atom("f"),
                        arity: 2,
                    },
                ],
                anno: Anno::new(1),
            },
            Form::Spec {
                target: SpecTarget::Local,
                name: atom("f"),
                arity: 1,
                clauses: vec![],
                anno: Anno::new(1),
            },
            // f/1: contains a local call f(x)... to f/2 (different arity)
            // and a self-remote call m:f(x) to f/1.
            function_form(
                "f",
                1,
                vec![
                    local_call("f", vec![atom_expr("x"), atom_expr("y")]), // f/2 call, keep
                    remote_call("m", "f", vec![atom_expr("x")]),           // m:f/1, rename
                    fun_ref(None, "f", 1),                                 // fun f/1, rename
                    fun_ref(Some("m"), "f", 1),                            // fun m:f/1, rename
                ],
            ),
            // f/2: a distinct function that stays put.
            function_form("f", 2, vec![atom_expr("ok")]),
        ],
    }
}

#[test]
fn rename_function_rewrites_all_reference_sites() {
    let m = rename_function_fixture();
    let out = RenameFunction {
        from: FunRef {
            name: atom("f"),
            arity: 1,
        },
        to: atom("g"),
    }
    .run(m)
    .unwrap();

    // Export: f/1 -> g/1, f/2 kept.
    let Form::Export { entries, .. } = &out.forms[1] else {
        panic!("expected export");
    };
    assert!(entries.contains(&FunRef {
        name: atom("g"),
        arity: 1
    }));
    assert!(entries.contains(&FunRef {
        name: atom("f"),
        arity: 2
    }));

    // Spec f/1 -> g/1.
    let Form::Spec { name, arity, .. } = &out.forms[2] else {
        panic!("expected spec");
    };
    assert_eq!((name.clone(), *arity), (atom("g"), 1));

    // Definition f/1 -> g/1.
    let Form::Function {
        name,
        arity,
        clauses,
        ..
    } = &out.forms[3]
    else {
        panic!("expected function");
    };
    assert_eq!((name.clone(), *arity), (atom("g"), 1));

    let body = &clauses[0].body;
    // Local call f(x, y) is f/2 -- unchanged.
    match &body[0] {
        Expr::Call { callee, .. } => assert!(
            matches!(callee.as_ref(), Expr::Atom { value, .. } if *value == atom("f")),
            "local call to f/2 (different arity) must NOT be renamed"
        ),
        _ => panic!("expected call"),
    }
    // Self-remote call m:f(x) -> m:g(x).
    match &body[1] {
        Expr::Call { callee, .. } => match callee.as_ref() {
            Expr::Remote { function, .. } => assert!(
                matches!(function.as_ref(), Expr::Atom { value, .. } if *value == atom("g")),
                "self-remote call renamed"
            ),
            _ => panic!("expected remote"),
        },
        _ => panic!("expected call"),
    }
    // fun f/1 -> fun g/1.
    match &body[2] {
        Expr::LocalFun { name, .. } => assert!(
            matches!(name.as_ref(), Expr::Atom { value, .. } if *value == atom("g")),
            "fun f/1 renamed"
        ),
        _ => panic!("expected fun ref"),
    }
    // fun m:f/1 -> fun m:g/1.
    match &body[3] {
        Expr::LocalFun { name, .. } => assert!(
            matches!(name.as_ref(), Expr::Atom { value, .. } if *value == atom("g")),
            "fun m:f/1 renamed"
        ),
        _ => panic!("expected fun ref"),
    }

    // The distinct f/2 definition is untouched.
    let Form::Function { name, arity, .. } = &out.forms[4] else {
        panic!("expected function");
    };
    assert_eq!((name.clone(), *arity), (atom("f"), 2));
}

#[test]
fn rename_function_round_trips() {
    let m = rename_function_fixture();
    let forward = RenameFunction {
        from: FunRef {
            name: atom("f"),
            arity: 1,
        },
        to: atom("g"),
    }
    .run(m.clone())
    .unwrap();
    let back = RenameFunction {
        from: FunRef {
            name: atom("g"),
            arity: 1,
        },
        to: atom("f"),
    }
    .run(forward)
    .unwrap();
    assert_eq!(m, back, "rename(f->g) then rename(g->f) is identity");
}

#[test]
fn rename_function_collision_errors() {
    // Rename f/1 -> f2 where f2/1 already exists.
    let m = Module {
        name: atom("m"),
        forms: vec![
            function_form("f", 1, vec![atom_expr("ok")]),
            function_form("f2", 1, vec![atom_expr("ok")]),
        ],
    };
    let err = RenameFunction {
        from: FunRef {
            name: atom("f"),
            arity: 1,
        },
        to: atom("f2"),
    }
    .run(m)
    .unwrap_err();
    assert!(
        matches!(
            err,
            RewriteError::RenameConflict {
                pass: "RenameFunction",
                ..
            }
        ),
        "collision must surface RenameConflict, got {err:?}"
    );
}

#[test]
fn rename_function_undefined_target_is_noop() {
    // No local `ghost/0` definition -> the pass must not touch a call to
    // a same-named BIF/imported function.
    let m = Module {
        name: atom("m"),
        forms: vec![function_form("f", 0, vec![local_call("ghost", vec![])])],
    };
    let out = RenameFunction {
        from: FunRef {
            name: atom("ghost"),
            arity: 0,
        },
        to: atom("phantom"),
    }
    .run(m.clone())
    .unwrap();
    assert_eq!(m, out, "renaming an undefined function is a no-op");
}

#[test]
fn rename_to_auto_imported_bif_with_unqualified_call_is_refused() {
    // Renaming foo/1 -> length/1 in a module that calls `length(L)`
    // unqualified would silently recapture that call site: before the
    // rename it resolves to the auto-imported BIF `erlang:length/1`;
    // after, it would resolve to the renamed local function. Refuse.
    let m = Module {
        name: atom("m"),
        forms: vec![
            Form::Module {
                name: atom("m"),
                anno: Anno::new(1),
            },
            function_form("foo", 1, vec![local_call("length", vec![var_expr("L")])]),
        ],
    };
    let err = RenameFunction {
        from: FunRef {
            name: atom("foo"),
            arity: 1,
        },
        to: atom("length"),
    }
    .run(m)
    .unwrap_err();
    assert!(
        matches!(
            err,
            RewriteError::RenameConflict {
                pass: "RenameFunction",
                ..
            }
        ),
        "renaming to a called auto-imported BIF must surface RenameConflict, got {err:?}"
    );
}

#[test]
fn rename_to_imported_function_with_unqualified_call_is_refused() {
    // Renaming foo/1 -> flatten/1 in a module that `-import`s
    // lists:flatten/1 and calls `flatten(X)` unqualified would recapture
    // that call site from the import to the renamed local function.
    let m = Module {
        name: atom("m"),
        forms: vec![
            Form::Module {
                name: atom("m"),
                anno: Anno::new(1),
            },
            Form::Import {
                module: atom("lists"),
                entries: vec![FunRef {
                    name: atom("flatten"),
                    arity: 1,
                }],
                anno: Anno::new(1),
            },
            function_form("foo", 1, vec![local_call("flatten", vec![var_expr("X")])]),
        ],
    };
    let err = RenameFunction {
        from: FunRef {
            name: atom("foo"),
            arity: 1,
        },
        to: atom("flatten"),
    }
    .run(m)
    .unwrap_err();
    assert!(
        matches!(
            err,
            RewriteError::RenameConflict {
                pass: "RenameFunction",
                ..
            }
        ),
        "renaming to a called imported function must surface RenameConflict, got {err:?}"
    );
}

fn rename_foo_to(to: &str, forms: Vec<Form>) -> Result<Module, RewriteError> {
    RenameFunction {
        from: FunRef {
            name: atom("foo"),
            arity: 1,
        },
        to: atom(to),
    }
    .run(Module {
        name: atom("m"),
        forms,
    })
}

fn assert_rename_conflict(result: Result<Module, RewriteError>, what: &str) {
    assert!(
        matches!(
            result,
            Err(RewriteError::RenameConflict {
                pass: "RenameFunction",
                ..
            })
        ),
        "{what} must surface RenameConflict, got {result:?}"
    );
}

#[test]
fn rename_to_explicitly_imported_name_is_refused_without_a_call() {
    let import = Form::Import {
        module: atom("lists"),
        entries: vec![FunRef {
            name: atom("flatten"),
            arity: 1,
        }],
        anno: Anno::new(1),
    };
    assert_rename_conflict(
        rename_foo_to(
            "flatten",
            vec![import, function_form("foo", 1, vec![atom_expr("ok")])],
        ),
        "renaming onto an explicit import",
    );
}

#[test]
fn rename_to_called_bif_through_a_fun_reference_is_refused() {
    assert_rename_conflict(
        rename_foo_to(
            "length",
            vec![function_form("foo", 1, vec![fun_ref(None, "length", 1)])],
        ),
        "renaming onto a BIF referenced as `fun length/1`",
    );
}

#[test]
fn rename_to_bif_called_in_a_guard_is_refused() {
    let guarded = Form::Function {
        name: atom("foo"),
        arity: 1,
        clauses: vec![Clause {
            patterns: vec![var_expr("L")],
            guards: vec![vec![local_call("length", vec![var_expr("L")])]],
            body: vec![atom_expr("ok")],
            anno: Anno::new(1),
        }],
        anno: Anno::new(1),
    };
    assert_rename_conflict(
        rename_foo_to("length", vec![guarded]),
        "renaming onto a BIF called in a guard",
    );
}

#[test]
fn rename_to_bif_used_in_a_record_default_is_refused() {
    // `-record(r, {f = fun length/1}).` would resolve to the renamed local.
    let record = Form::Record {
        name: atom("r"),
        fields: vec![RecordFieldDecl {
            name: atom("f"),
            default: Some(RecordFieldInit {
                name: RecordFieldInitName::Named(atom("f")),
                value: fun_ref(None, "length", 1),
                anno: Anno::new(1),
            }),
            field_type: None,
            anno: Anno::new(1),
        }],
        anno: Anno::new(1),
    };
    assert_rename_conflict(
        rename_foo_to(
            "length",
            vec![record, function_form("foo", 1, vec![atom_expr("ok")])],
        ),
        "renaming onto a BIF referenced in a record default",
    );
}

#[test]
fn rename_rewrites_calls_inside_record_and_native_record_defaults() {
    let record = Form::Record {
        name: atom("r"),
        fields: vec![RecordFieldDecl {
            name: atom("x"),
            default: Some(RecordFieldInit {
                name: RecordFieldInitName::Named(atom("x")),
                value: local_call("helper", vec![]),
                anno: Anno::new(1),
            }),
            field_type: None,
            anno: Anno::new(1),
        }],
        anno: Anno::new(1),
    };
    let native_record = Form::NativeRecord {
        name: atom("nr"),
        fields: vec![RecordFieldDecl {
            name: atom("y"),
            default: Some(RecordFieldInit {
                name: RecordFieldInitName::Named(atom("y")),
                value: local_call("helper", vec![]),
                anno: Anno::new(2),
            }),
            field_type: None,
            anno: Anno::new(2),
        }],
        anno: Anno::new(2),
    };
    let module = Module {
        name: atom("m"),
        forms: vec![
            record,
            native_record,
            function_form("helper", 0, vec![atom_expr("ok")]),
        ],
    };
    let out = RenameFunction {
        from: FunRef {
            name: atom("helper"),
            arity: 0,
        },
        to: atom("renamed"),
    }
    .run(module)
    .expect("rename succeeds");
    match &out.forms[0] {
        Form::Record { fields, .. } => {
            assert_eq!(
                fields[0].default.as_ref().unwrap().value,
                local_call("renamed", vec![])
            );
        }
        other => panic!("expected Record form, got {other:?}"),
    }
    match &out.forms[1] {
        Form::NativeRecord { fields, .. } => {
            assert_eq!(
                fields[0].default.as_ref().unwrap().value,
                local_call("renamed", vec![])
            );
        }
        other => panic!("expected NativeRecord form, got {other:?}"),
    }
}

#[test]
fn rename_to_modern_type_test_is_refused_while_the_legacy_guard_is_used() {
    let guarded = Form::Function {
        name: atom("foo"),
        arity: 1,
        clauses: vec![Clause {
            patterns: vec![var_expr("X")],
            guards: vec![vec![local_call("integer", vec![var_expr("X")])]],
            body: vec![atom_expr("ok")],
            anno: Anno::new(1),
        }],
        anno: Anno::new(1),
    };
    assert_rename_conflict(
        rename_foo_to("is_integer", vec![guarded]),
        "renaming onto the modern spelling of a legacy guard test",
    );
}

#[test]
fn rename_function_updates_on_load_and_only_self_qualified_specs() {
    let on_load_with = |name: &str, zero: Term| Form::WildAttribute {
        name: atom("on_load"),
        value: Term::Tuple(vec![Term::Atom(atom(name)), zero]),
        anno: Anno::new(1),
    };
    let on_load = |name: &str| on_load_with(name, Term::SmallInteger(0));
    let spec = |target| Form::Spec {
        target,
        name: atom("foo"),
        arity: 0,
        clauses: vec![],
        anno: Anno::new(1),
    };
    let rename = |forms| {
        RenameFunction {
            from: FunRef {
                name: atom("foo"),
                arity: 0,
            },
            to: atom("bar"),
        }
        .run(Module {
            name: atom("m"),
            forms,
        })
        .unwrap()
    };
    let out = rename(vec![
        on_load("foo"),
        spec(SpecTarget::Remote { module: atom("m") }),
        spec(SpecTarget::Remote {
            module: atom("other"),
        }),
        function_form("foo", 0, vec![atom_expr("ok")]),
    ]);
    assert_eq!(out.forms[0], on_load("bar"));
    let Form::Spec { name, .. } = &out.forms[1] else {
        panic!("expected spec");
    };
    assert_eq!(*name, atom("bar"), "self-qualified spec is renamed");
    let Form::Spec { name, .. } = &out.forms[2] else {
        panic!("expected spec");
    };
    assert_eq!(*name, atom("foo"), "another module's spec is left alone");
    // The abstract format may carry the zero as a full integer term.
    let out = rename(vec![
        on_load_with("foo", Term::Integer(0)),
        function_form("foo", 0, vec![atom_expr("ok")]),
    ]);
    assert_eq!(out.forms[0], on_load_with("bar", Term::Integer(0)));
}

#[test]
fn rename_to_bif_name_without_call_is_allowed() {
    // A BIF-shaped target name that the module never calls unqualified is
    // not a capture: the rename proceeds. (Here `length` is a BIF but the
    // module has no `length(...)` call site.)
    let m = Module {
        name: atom("m"),
        forms: vec![
            Form::Module {
                name: atom("m"),
                anno: Anno::new(1),
            },
            function_form("foo", 1, vec![atom_expr("ok")]),
        ],
    };
    let out = RenameFunction {
        from: FunRef {
            name: atom("foo"),
            arity: 1,
        },
        to: atom("length"),
    }
    .run(m)
    .unwrap();
    let Form::Function { name, arity, .. } = &out.forms[1] else {
        panic!("expected function");
    };
    assert_eq!(
        (name.clone(), *arity),
        (atom("length"), 1),
        "renaming to an un-called BIF-shaped name proceeds"
    );
}

// ---------------------------------------------------------------------------
// ConstantFold
// ---------------------------------------------------------------------------

fn case_expr(subject: Expr, clauses: Vec<(Expr, Vec<Expr>)>) -> Expr {
    Expr::Case {
        subject: Box::new(subject),
        clauses: clauses
            .into_iter()
            .map(|(pat, body)| Clause {
                patterns: vec![pat],
                guards: vec![],
                body,
                anno: Anno::new(1),
            })
            .collect(),
        anno: Anno::new(1),
    }
}

fn fold(m: Module) -> Module {
    ConstantFold.run(m).unwrap()
}

fn single_body_module(body: Vec<Expr>) -> Module {
    Module {
        name: atom("m"),
        forms: vec![function_form("f", 0, body)],
    }
}

fn first_body_expr(m: &Module) -> &Expr {
    let Form::Function { clauses, .. } = &m.forms[0] else {
        panic!("expected function");
    };
    &clauses[0].body[0]
}

#[test]
fn fold_selects_literal_matching_clause() {
    // case true of true -> matched; false -> other end  =>  matched
    let c = case_expr(
        atom_expr("true"),
        vec![
            (atom_expr("true"), vec![atom_expr("matched")]),
            (atom_expr("false"), vec![atom_expr("other")]),
        ],
    );
    let out = fold(single_body_module(vec![c]));
    assert_eq!(
        first_body_expr(&out),
        &atom_expr("matched"),
        "case on literal true folds to the true-arm body"
    );
}

#[test]
fn fold_skips_definite_non_match_clauses() {
    // case 2 of 1 -> a; 2 -> b; _ -> c end  =>  b
    let c = case_expr(
        int_expr(2),
        vec![
            (int_expr(1), vec![atom_expr("a")]),
            (int_expr(2), vec![atom_expr("b")]),
            (var_expr("_"), vec![atom_expr("c")]),
        ],
    );
    let out = fold(single_body_module(vec![c]));
    assert_eq!(first_body_expr(&out), &atom_expr("b"));
}

#[test]
fn fold_leaves_non_literal_subject() {
    // case X of _ -> ok end  -- X is not a literal, unchanged.
    let c = case_expr(var_expr("X"), vec![(var_expr("_"), vec![atom_expr("ok")])]);
    let m = single_body_module(vec![c.clone()]);
    let out = fold(m);
    assert_eq!(first_body_expr(&out), &c, "non-literal subject left as-is");
}

#[test]
fn fold_leaves_binding_variable_first_clause() {
    // case true of X -> use(X) end  -- X binds the subject; not folded.
    let c = case_expr(
        atom_expr("true"),
        vec![(var_expr("X"), vec![local_call("use", vec![var_expr("X")])])],
    );
    let m = single_body_module(vec![c.clone()]);
    let out = fold(m);
    assert_eq!(
        first_body_expr(&out),
        &c,
        "a binding-variable pattern is undecidable and must not fold"
    );
}

#[test]
fn fold_wraps_multi_expr_body_in_block() {
    // case ok of ok -> a, b end  =>  begin a, b end
    let c = case_expr(
        atom_expr("ok"),
        vec![(atom_expr("ok"), vec![atom_expr("a"), atom_expr("b")])],
    );
    let out = fold(single_body_module(vec![c]));
    match first_body_expr(&out) {
        Expr::Block { body, .. } => {
            assert_eq!(body.as_slice(), &[atom_expr("a"), atom_expr("b")]);
        }
        other => panic!("expected block, got {other:?}"),
    }
}

#[test]
fn desugar_then_fold_collapses_short_circuit() {
    // f() -> true andalso ok.
    // desugar -> case true of true -> ok; false -> false; Cov -> error end
    // fold    -> ok
    let m = single_body_module(vec![Expr::BinOp {
        op: BinOpKind::AndAlso,
        left: Box::new(atom_expr("true")),
        right: Box::new(atom_expr("ok")),
        anno: Anno::new(1),
    }]);
    let out = run_passes(m, &[&DesugarBooleanOps::default(), &ConstantFold]).unwrap();
    assert_eq!(
        first_body_expr(&out),
        &atom_expr("ok"),
        "`true andalso ok` desugars-then-folds to `ok`"
    );
}

#[test]
fn fold_matches_char_pattern_against_integer_subject() {
    // case $a of 97 -> a; _ -> b end  =>  a
    // In Erlang `$a` IS the integer 97, so `$a =:= 97` is true; the
    // integer clause must be selected, not skipped.
    let c = case_expr(
        char_expr(97),
        vec![
            (int_expr(97), vec![atom_expr("a")]),
            (var_expr("_"), vec![atom_expr("b")]),
        ],
    );
    let out = fold(single_body_module(vec![c]));
    assert_eq!(
        first_body_expr(&out),
        &atom_expr("a"),
        "a Char subject folds against an equal-valued Integer pattern (`$a =:= 97`)"
    );
}

#[test]
fn fold_matches_integer_subject_against_char_pattern() {
    // Symmetric direction: case 97 of $a -> a; _ -> b end  =>  a
    let c = case_expr(
        int_expr(97),
        vec![
            (char_expr(97), vec![atom_expr("a")]),
            (var_expr("_"), vec![atom_expr("b")]),
        ],
    );
    let out = fold(single_body_module(vec![c]));
    assert_eq!(
        first_body_expr(&out),
        &atom_expr("a"),
        "an Integer subject folds against an equal-valued Char pattern"
    );
}

#[test]
fn fold_keeps_float_pattern_distinct_from_integer() {
    // case 1 of 1.0 -> a; _ -> b end must NOT fold to `a`: in Erlang
    // `=:=` is exact, so `1 =:= 1.0` is false. A Float is not a decidable
    // literal, so the case is left untouched rather than mis-selected.
    let c = case_expr(
        int_expr(1),
        vec![
            (float_expr(1.0), vec![atom_expr("a")]),
            (var_expr("_"), vec![atom_expr("b")]),
        ],
    );
    let out = fold(single_body_module(vec![c.clone()]));
    assert_eq!(
        first_body_expr(&out),
        &c,
        "a Float pattern is not `=:=` an Integer subject; the case must not fold to `a`"
    );
}

#[test]
fn fold_is_idempotent() {
    let c = case_expr(
        atom_expr("true"),
        vec![
            (atom_expr("true"), vec![atom_expr("matched")]),
            (atom_expr("false"), vec![atom_expr("other")]),
        ],
    );
    let once = fold(single_body_module(vec![c]));
    let twice = fold(once.clone());
    assert_eq!(once, twice, "ConstantFold is idempotent");
}
