// Unit tests for validate.
//
// Uses hand-constructed Module and CallbackSurface values.

use erly_symbols::Atom;
use erly_syntax::behaviours::{
    CallbackSurface, FunRef, FunctionType, extract_callback_surface, validate,
};
use erly_syntax::erl_ast::{Anno, Form, Module, SpecTarget, TypeExpr};

fn any_type() -> TypeExpr {
    TypeExpr::Call {
        module: None,
        name: "any".parse().expect("atom"),
        args: vec![],
        anno: Anno::new(1),
    }
}

fn a(s: &str) -> Atom {
    s.parse().expect("valid atom")
}

fn anno() -> Anno {
    Anno::new(1)
}

fn fun_ref(name: &str, arity: u32) -> FunRef {
    FunRef {
        name: a(name),
        arity,
    }
}

fn trivial_function_type() -> FunctionType {
    FunctionType {
        args: vec![],
        result: any_type(),
        constraints: vec![],
        anno: anno(),
    }
}

fn module_with_exports(name: &str, exports: Vec<FunRef>) -> Module {
    let export_form = Form::Export {
        entries: exports,
        anno: anno(),
    };
    Module {
        name: a(name),
        forms: vec![
            Form::Module {
                name: a(name),
                anno: anno(),
            },
            export_form,
        ],
    }
}

/// Build a simple CallbackSurface with the given required and optional callbacks.
fn surface(behaviour: &str, required: &[(&str, u32)], optional: &[(&str, u32)]) -> CallbackSurface {
    let callbacks = required
        .iter()
        .chain(optional.iter())
        .map(
            |(name, arity)| erly_syntax::behaviours::types::CallbackDecl {
                name: a(name),
                arity: *arity,
                clauses: vec![trivial_function_type()],
            },
        )
        .collect();
    let optional_vec: Vec<FunRef> = optional
        .iter()
        .map(|(name, arity)| fun_ref(name, *arity))
        .collect();
    CallbackSurface {
        behaviour: a(behaviour),
        callbacks,
        optional: optional_vec,
    }
}

// ----------------------------------------------------------------
// All required present -> is_complete true
// ----------------------------------------------------------------

#[test]
fn all_required_present_is_complete() {
    let s = surface("gen_server", &[("init", 1), ("handle_call", 3)], &[]);
    let impl_m = module_with_exports(
        "my_server",
        vec![fun_ref("init", 1), fun_ref("handle_call", 3)],
    );
    let v = validate(&impl_m, &s);
    assert!(v.is_complete(), "all required present: should be complete");
    assert!(v.missing_required.is_empty());
    assert_eq!(v.present_required.len(), 2);
}

// ----------------------------------------------------------------
// One required missing
// ----------------------------------------------------------------

#[test]
fn one_required_missing() {
    let s = surface(
        "gen_server",
        &[("init", 1), ("handle_call", 3), ("handle_cast", 2)],
        &[],
    );
    // impl exports handle_call and handle_cast but NOT init/1
    let impl_m = module_with_exports(
        "incomplete_server",
        vec![fun_ref("handle_call", 3), fun_ref("handle_cast", 2)],
    );
    let v = validate(&impl_m, &s);
    assert!(!v.is_complete());
    assert_eq!(v.missing_required.len(), 1);
    assert_eq!(v.missing_required[0].name.as_str(), "init");
    assert_eq!(v.missing_required[0].arity, 1);
    assert_eq!(v.present_required.len(), 2);
}

// ----------------------------------------------------------------
// Optional callback present
// ----------------------------------------------------------------

#[test]
fn optional_present_in_present_optional() {
    let s = surface("gen_server", &[("init", 1)], &[("terminate", 2)]);
    let impl_m = module_with_exports(
        "server_with_terminate",
        vec![fun_ref("init", 1), fun_ref("terminate", 2)],
    );
    let v = validate(&impl_m, &s);
    assert!(v.is_complete());
    assert_eq!(v.present_optional.len(), 1);
    assert_eq!(v.present_optional[0].name.as_str(), "terminate");
    assert!(v.absent_optional.is_empty());
}

// ----------------------------------------------------------------
// Optional callback absent
// ----------------------------------------------------------------

#[test]
fn optional_absent_in_absent_optional() {
    let s = surface("gen_server", &[("init", 1)], &[("terminate", 2)]);
    let impl_m = module_with_exports("server_no_terminate", vec![fun_ref("init", 1)]);
    let v = validate(&impl_m, &s);
    assert!(v.is_complete());
    assert!(v.present_optional.is_empty());
    assert_eq!(v.absent_optional.len(), 1);
    assert_eq!(v.absent_optional[0].name.as_str(), "terminate");
}

// ----------------------------------------------------------------
// Export with non-callback name is ignored
// ----------------------------------------------------------------

#[test]
fn extra_export_not_in_any_output() {
    let s = surface("gen_server", &[("init", 1)], &[]);
    // impl exports init/1 (required) and start_link/0 (not a callback)
    let impl_m = module_with_exports(
        "full_server",
        vec![fun_ref("init", 1), fun_ref("start_link", 0)],
    );
    let v = validate(&impl_m, &s);
    assert!(v.is_complete());
    // start_link/0 is not in any callback bucket
    let all_funs: Vec<&FunRef> = v
        .missing_required
        .iter()
        .chain(v.present_required.iter())
        .chain(v.present_optional.iter())
        .chain(v.absent_optional.iter())
        .collect();
    assert!(
        all_funs.iter().all(|fr| fr.name.as_str() != "start_link"),
        "start_link/0 should not appear in any validation output bucket"
    );
}

// ----------------------------------------------------------------
// Complete surface from extract_callback_surface (integration)
// ----------------------------------------------------------------

// ----------------------------------------------------------------
// Multiple Export forms -- flatten path
// ----------------------------------------------------------------

/// Build a module with two separate Export forms; exercises the
/// `.flatten()` over all `Form::Export` entries in `validate`.
fn module_with_two_export_forms(name: &str, first: Vec<FunRef>, second: Vec<FunRef>) -> Module {
    Module {
        name: a(name),
        forms: vec![
            Form::Module {
                name: a(name),
                anno: anno(),
            },
            Form::Export {
                entries: first,
                anno: anno(),
            },
            Form::Export {
                entries: second,
                anno: anno(),
            },
        ],
    }
}

#[test]
fn multiple_export_forms_are_flattened() {
    // init/1 is exported in the first form; handle_call/3 in the second.
    // Both should be visible to validate so the surface counts as complete.
    let s = surface(
        "gen_server",
        &[("init", 1), ("handle_call", 3)],
        &[("terminate", 2)],
    );
    let impl_m = module_with_two_export_forms(
        "split_export_server",
        vec![fun_ref("init", 1)],
        vec![fun_ref("handle_call", 3), fun_ref("terminate", 2)],
    );
    let v = validate(&impl_m, &s);
    assert!(
        v.is_complete(),
        "split-across-two-Export-forms must be flattened: {v:?}"
    );
    assert_eq!(v.present_required.len(), 2);
    assert_eq!(v.present_optional.len(), 1);
    assert_eq!(v.present_optional[0].name.as_str(), "terminate");
    assert!(v.missing_required.is_empty());
}

#[test]
fn validate_against_extracted_surface() {
    use erly_etf::Term;

    // Build a minimal behaviour module with init/1 required, terminate/2 optional.
    let optional_list = Term::List {
        elements: vec![Term::Tuple(vec![
            Term::Atom(a("terminate")),
            Term::SmallInteger(2),
        ])],
        tail: Box::new(Term::Nil),
    };
    let behaviour_m = Module {
        name: a("my_behaviour"),
        forms: vec![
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
                value: optional_list,
                anno: anno(),
            },
        ],
    };
    let surface = extract_callback_surface(&behaviour_m);

    let impl_m = module_with_exports(
        "my_impl",
        vec![fun_ref("init", 1), fun_ref("start_link", 0)],
    );
    let v = validate(&impl_m, &surface);
    assert!(v.is_complete());
    assert_eq!(v.present_required.len(), 1);
    assert_eq!(v.present_required[0].name.as_str(), "init");
    assert_eq!(v.absent_optional.len(), 1);
    assert_eq!(v.absent_optional[0].name.as_str(), "terminate");
}

// ----------------------------------------------------------------
// -compile(export_all) effective exports
// ----------------------------------------------------------------

/// The compiler checks behaviour callbacks against the *effective*
/// exports: under `-compile(export_all)` every defined function is
/// exported (`erl_lint.erl:1523-1537,2100-2106`), even though no
/// `-export` attribute exists. The validator must not report a
/// required callback missing for such a module.
#[test]
fn export_all_satisfies_required_callbacks() {
    let s = surface("gen_server", &[("init", 1)], &[]);
    let impl_m = Module {
        name: a("export_all_server"),
        forms: vec![
            Form::Module {
                name: a("export_all_server"),
                anno: anno(),
            },
            // -compile(export_all).
            Form::Compile {
                options: erly_etf::Term::Atom(a("export_all")),
                anno: anno(),
            },
            Form::Function {
                name: a("init"),
                arity: 1,
                clauses: vec![],
                anno: anno(),
            },
        ],
    };
    let v = validate(&impl_m, &s);
    assert!(
        v.is_complete(),
        "export_all must make init/1 effectively exported: {v:?}"
    );
    assert!(v.missing_required.is_empty());
    assert_eq!(v.present_required.len(), 1);
}

/// `-compile([export_all, debug_info]).` (option list shape) behaves
/// the same as the bare atom form.
#[test]
fn export_all_in_option_list_satisfies_required_callbacks() {
    let s = surface("gen_server", &[("init", 1)], &[]);
    let impl_m = Module {
        name: a("export_all_list_server"),
        forms: vec![
            Form::Module {
                name: a("export_all_list_server"),
                anno: anno(),
            },
            Form::Compile {
                options: erly_etf::Term::List {
                    elements: vec![
                        erly_etf::Term::Atom(a("debug_info")),
                        erly_etf::Term::Atom(a("export_all")),
                    ],
                    tail: Box::new(erly_etf::Term::Nil),
                },
                anno: anno(),
            },
            Form::Function {
                name: a("init"),
                arity: 1,
                clauses: vec![],
                anno: anno(),
            },
        ],
    };
    let v = validate(&impl_m, &s);
    assert!(v.is_complete(), "list-shaped export_all must work: {v:?}");
}

/// Without export_all the module still needs the explicit `-export`:
/// a defined-but-unexported callback stays missing.
#[test]
fn defined_but_unexported_stays_missing_without_export_all() {
    let s = surface("gen_server", &[("init", 1)], &[]);
    let impl_m = Module {
        name: a("quiet_server"),
        forms: vec![
            Form::Module {
                name: a("quiet_server"),
                anno: anno(),
            },
            Form::Function {
                name: a("init"),
                arity: 1,
                clauses: vec![],
                anno: anno(),
            },
        ],
    };
    let v = validate(&impl_m, &s);
    assert!(
        !v.is_complete(),
        "a defined function with no export and no export_all stays missing"
    );
    assert_eq!(v.missing_required.len(), 1);
}
