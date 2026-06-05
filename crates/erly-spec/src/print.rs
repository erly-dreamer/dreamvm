//! Source-level pretty-printer for [`SpecDb`] and its components.
//!
//! Output is ASCII Erlang source. The bar (per scope doc) is
//! *structural equivalence after re-parse*, not byte-for-byte equality
//! with `erl_pp`. Whitespace, parenthesisation, and column layout are
//! this crate's choices; the meaning of the printed source is the
//! contract.
//!
//! ## Reuse of erly-erl-ast's printer
//!
//! `erly-erl-ast` already prints the form variants we care about
//! (`-type`, `-opaque`, `-nominal`, `-spec`, `-callback`,
//! `-export_type` / `-optional_callbacks` via the wild-attribute path).
//! Rather than duplicate ~150 lines of atom-quoting / type-expr /
//! function-type code, we construct synthetic `Form`s and call
//! `erly_erl_ast::print_form`. For [`print_type_expr`] and
//! [`print_function_type`] we slice the result -- the wrapping form is
//! standard and the trailing `.\n` and leading prefix are stable across
//! the erly-erl-ast printer's output.
//!
//! Per ADR 0005 / directive at chunk-start: erly-erl-ast is not asked
//! to expose a public `print_type_expr` helper as part of this chunk.
//! That request, if it earns its place, lands as a focused erly-erl-ast
//! follow-up rather than a piggy-back commit.

use erly_erl_ast::{Anno, Form, FunctionType, SpecTarget, TypeExpr, TypeKind, TypeVar, print_form};
use erly_symbols::{Atom, ModuleRef};

use crate::types::{Callback, Spec, SpecDb, TypeDecl, TypeDeclKind};

/// Pretty-print an entire [`SpecDb`] back to source-level Erlang.
///
/// Section order is fixed:
///
/// 1. type declarations (`-type` / `-opaque` / `-nominal`),
/// 2. exported types (`-export_type`),
/// 3. function specs (`-spec`),
/// 4. callbacks (`-callback`),
/// 5. optional callbacks (`-optional_callbacks`).
///
/// Within each section, entries appear in `BTreeMap` / `BTreeSet`
/// iteration order (lexicographic by `FunctionRef` / `TypeRef`). The
/// resulting output is deterministic across runs and across processes.
pub fn print_spec_db(db: &SpecDb) -> String {
    let mut out = String::new();

    for decl in db.types.values() {
        out.push_str(&print_type_decl(decl));
    }

    if !db.exported_types.is_empty() {
        out.push_str("-export_type([");
        for (i, t) in db.exported_types.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            push_atom(&mut out, t.name());
            out.push('/');
            out.push_str(&t.arity().to_string());
        }
        out.push_str("]).\n");
    }

    for spec in db.specs.values() {
        out.push_str(&print_spec_in_module(spec, &db.module));
    }

    for cb in db.callbacks.values() {
        out.push_str(&print_callback(cb));
    }

    if !db.optional_callbacks.is_empty() {
        out.push_str("-optional_callbacks([");
        for (i, fref) in db.optional_callbacks.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            push_atom(&mut out, fref.name());
            out.push('/');
            out.push_str(&fref.arity().to_string());
        }
        out.push_str("]).\n");
    }

    out
}

/// Pretty-print a single [`Spec`]. Output ends in `.\n`.
///
/// This standalone entry point has no notion of a "home module," so it
/// always emits the local form (`-spec Name(...) -> ...`) and ignores
/// `spec.function.module()`. Callers that know which module owns the
/// declaration -- e.g. when rendering an entire [`SpecDb`] -- should
/// use [`print_spec_in_module`] so a spec for a function in another
/// module renders as the module-qualified `-spec M:F(...) -> ...` form.
pub fn print_spec(spec: &Spec) -> String {
    print_form(&Form::Spec {
        target: SpecTarget::Local,
        name: spec.function.name().clone(),
        arity: u32::from(spec.function.arity()),
        clauses: spec.clauses.clone(),
        anno: spec.anno.clone(),
    })
}

/// Pretty-print a single [`Spec`] given the home module the declaration
/// is being rendered into.
///
/// If `spec.function.module() == home`, this emits the local form
/// (`-spec Name(...) -> ...`); otherwise it emits the module-qualified
/// remote form (`-spec Module:Name(...) -> ...`). Output ends in `.\n`.
///
/// `home` is expected to be a `ModuleRef::Erlang(_)` -- erly-spec only
/// renders Erlang source. Non-Erlang variants fall through to the local
/// form (no qualifier prefix); the surrounding `SpecDb` invariant
/// (`SpecDb::module` is `ModuleRef::Erlang`) keeps that branch unreached
/// in practice.
pub fn print_spec_in_module(spec: &Spec, home: &ModuleRef) -> String {
    let target = if spec.function.module() == home {
        SpecTarget::Local
    } else {
        match spec.function.module() {
            ModuleRef::Erlang(atom) => SpecTarget::Remote {
                module: atom.clone(),
            },
            _ => SpecTarget::Local,
        }
    };
    print_form(&Form::Spec {
        target,
        name: spec.function.name().clone(),
        arity: u32::from(spec.function.arity()),
        clauses: spec.clauses.clone(),
        anno: spec.anno.clone(),
    })
}

/// Pretty-print a single [`TypeDecl`]. Output ends in `.\n`.
pub fn print_type_decl(t: &TypeDecl) -> String {
    print_form(&Form::Type {
        kind: map_kind(t.kind),
        name: t.type_ref.name().clone(),
        params: t
            .params
            .iter()
            .map(|name| TypeVar { name: name.clone() })
            .collect(),
        body: t.body.clone(),
        anno: t.anno.clone(),
    })
}

/// Pretty-print a single [`Callback`]. Output ends in `.\n`.
pub fn print_callback(c: &Callback) -> String {
    print_form(&Form::Spec {
        target: SpecTarget::Callback,
        name: c.function.name().clone(),
        arity: u32::from(c.function.arity()),
        clauses: c.clauses.clone(),
        anno: c.anno.clone(),
    })
}

/// Pretty-print a [`TypeExpr`] standalone (no surrounding `-type`
/// declaration).
///
/// Implementation: wrap in a placeholder `-type _t() :: <body>.\n`
/// form, slice off the wrapper. The wrapper is canonical so the slice
/// is robust across erly-erl-ast print-format tweaks.
pub fn print_type_expr(t: &TypeExpr) -> String {
    let placeholder: Atom = "erly_spec_placeholder"
        .parse()
        .expect("placeholder atom is valid");
    let synthetic = Form::Type {
        kind: TypeKind::Type,
        name: placeholder,
        params: Vec::new(),
        body: t.clone(),
        anno: Anno::default(),
    };
    let printed = print_form(&synthetic);
    // Format: "-type erly_spec_placeholder() :: <body>.\n"
    let prefix = "-type erly_spec_placeholder() :: ";
    let body_and_tail = printed
        .strip_prefix(prefix)
        .expect("erly-erl-ast Form::Type printer changed shape");
    body_and_tail
        .strip_suffix(".\n")
        .expect("erly-erl-ast Form::Type printer changed shape")
        .to_string()
}

/// Pretty-print a [`FunctionType`] as `(Args) -> Result [when
/// Constraints]`. No leading function name, no trailing `.\n`.
///
/// Implementation: wrap in `-spec _f<clause>.\n`, strip the wrapper.
pub fn print_function_type(ft: &FunctionType) -> String {
    let placeholder: Atom = "erly_spec_placeholder"
        .parse()
        .expect("placeholder atom is valid");
    let synthetic = Form::Spec {
        target: SpecTarget::Local,
        name: placeholder,
        arity: ft.args.len() as u32,
        clauses: vec![ft.clone()],
        anno: Anno::default(),
    };
    let printed = print_form(&synthetic);
    // Format: "-spec erly_spec_placeholder(Args) -> Result [when ...].\n"
    let prefix = "-spec erly_spec_placeholder";
    let body_and_tail = printed
        .strip_prefix(prefix)
        .expect("erly-erl-ast Form::Spec printer changed shape");
    body_and_tail
        .strip_suffix(".\n")
        .expect("erly-erl-ast Form::Spec printer changed shape")
        .to_string()
}

// ---------------------------------------------------------------------------
// helpers
// ---------------------------------------------------------------------------

fn map_kind(kind: TypeDeclKind) -> TypeKind {
    match kind {
        TypeDeclKind::Type => TypeKind::Type,
        TypeDeclKind::Opaque => TypeKind::Opaque,
        TypeDeclKind::Nominal => TypeKind::Nominal,
    }
}

/// Append an atom to `out`, quoting if necessary. Delegates to the
/// canonical `erly_symbols::push_atom_name` helper (ADR 0004).
fn push_atom(out: &mut String, atom: &Atom) {
    erly_symbols::push_atom_name(out, atom.as_str());
}

// ---------------------------------------------------------------------------
// Inline tests for print round-trip stability
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use erly_erl_ast::{FunctionType, FunctionTypeShape, ListKind, TypeConstraint, TypeExpr};
    use erly_symbols::{Atom, FunctionRef, ModuleRef, TypeRef};

    fn erlang_module(s: &str) -> ModuleRef {
        ModuleRef::Erlang(Atom::known(s))
    }

    fn integer_call() -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: Atom::known("integer"),
            args: Vec::new(),
            anno: Anno::default(),
        }
    }

    fn atom_call() -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: Atom::known("atom"),
            args: Vec::new(),
            anno: Anno::default(),
        }
    }

    #[test]
    fn print_type_expr_strips_wrapper() {
        let printed = print_type_expr(&integer_call());
        assert_eq!(printed, "integer()");
    }

    #[test]
    fn print_type_expr_handles_list() {
        let list = TypeExpr::List {
            element: Box::new(integer_call()),
            list_kind: ListKind::Proper,
            anno: Anno::default(),
        };
        assert_eq!(print_type_expr(&list), "[integer()]");
    }

    #[test]
    fn print_function_type_no_constraints() {
        let ft = FunctionType {
            args: vec![integer_call()],
            result: atom_call(),
            constraints: Vec::new(),
            anno: Anno::default(),
        };
        assert_eq!(print_function_type(&ft), "(integer()) -> atom()");
    }

    #[test]
    fn print_function_type_zero_arg() {
        let ft = FunctionType {
            args: Vec::new(),
            result: atom_call(),
            constraints: Vec::new(),
            anno: Anno::default(),
        };
        assert_eq!(print_function_type(&ft), "() -> atom()");
    }

    #[test]
    fn print_type_decl_renders_alias() {
        let decl = TypeDecl {
            kind: TypeDeclKind::Type,
            type_ref: TypeRef::new(erlang_module("m"), Atom::known("ints"), 0),
            params: Vec::new(),
            body: TypeExpr::List {
                element: Box::new(integer_call()),
                list_kind: ListKind::Proper,
                anno: Anno::default(),
            },
            anno: Anno::default(),
        };
        assert_eq!(print_type_decl(&decl), "-type ints() :: [integer()].\n");
    }

    #[test]
    fn print_type_decl_renders_opaque() {
        let decl = TypeDecl {
            kind: TypeDeclKind::Opaque,
            type_ref: TypeRef::new(erlang_module("m"), Atom::known("h"), 0),
            params: Vec::new(),
            body: integer_call(),
            anno: Anno::default(),
        };
        assert_eq!(print_type_decl(&decl), "-opaque h() :: integer().\n");
    }

    #[test]
    fn print_type_decl_renders_nominal() {
        let decl = TypeDecl {
            kind: TypeDeclKind::Nominal,
            type_ref: TypeRef::new(erlang_module("m"), Atom::known("n"), 0),
            params: Vec::new(),
            body: integer_call(),
            anno: Anno::default(),
        };
        assert_eq!(print_type_decl(&decl), "-nominal n() :: integer().\n");
    }

    #[test]
    fn print_spec_renders_local() {
        let spec = Spec {
            function: FunctionRef::new(erlang_module("m"), Atom::known("f"), 1),
            clauses: vec![FunctionType {
                args: vec![integer_call()],
                result: atom_call(),
                constraints: Vec::new(),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        };
        assert_eq!(print_spec(&spec), "-spec f(integer()) -> atom().\n");
    }

    #[test]
    fn print_callback_renders() {
        let cb = Callback {
            function: FunctionRef::new(erlang_module("m"), Atom::known("init"), 0),
            clauses: vec![FunctionType {
                args: Vec::new(),
                result: atom_call(),
                constraints: Vec::new(),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        };
        assert_eq!(print_callback(&cb), "-callback init() -> atom().\n");
    }

    #[test]
    fn print_function_type_with_fun_shape() {
        // -spec f(fun((integer()) -> atom())) -> ok.
        let ft = FunctionType {
            args: vec![TypeExpr::Fun {
                spec: FunctionTypeShape::Fixed {
                    args: vec![integer_call()],
                    result: Box::new(atom_call()),
                },
                anno: Anno::default(),
            }],
            result: TypeExpr::Atom {
                value: Atom::known("ok"),
                anno: Anno::default(),
            },
            constraints: Vec::new(),
            anno: Anno::default(),
        };
        assert!(print_function_type(&ft).contains("fun(("));
    }

    // -----------------------------------------------------------------
    // print_function_type with a when-clause constraint
    // -----------------------------------------------------------------

    #[test]
    fn print_function_type_with_constraints() {
        // Represents: (X) -> X when X :: integer()
        let x = Atom::known("X");
        let constraint = TypeConstraint {
            name: Atom::known("is_subtype"),
            args: vec![
                TypeExpr::Var {
                    name: x.clone(),
                    anno: Anno::default(),
                },
                integer_call(),
            ],
            anno: Anno::default(),
        };
        let ft = FunctionType {
            args: vec![TypeExpr::Var {
                name: x.clone(),
                anno: Anno::default(),
            }],
            result: TypeExpr::Var {
                name: x,
                anno: Anno::default(),
            },
            constraints: vec![constraint],
            anno: Anno::default(),
        };
        let printed = print_function_type(&ft);
        // Must contain the when clause with the Var :: Type shorthand.
        assert!(
            printed.contains("when"),
            "expected 'when' in output, got: {printed}"
        );
        assert!(
            printed.contains(":: integer()"),
            "expected constraint body in output, got: {printed}"
        );
    }

    // -----------------------------------------------------------------
    // print_type_decl with type parameters
    // -----------------------------------------------------------------

    #[test]
    fn print_type_decl_with_params() {
        // -type pair(A, B) :: {A, B}.
        let a = Atom::known("A");
        let b = Atom::known("B");
        let decl = TypeDecl {
            kind: TypeDeclKind::Type,
            type_ref: TypeRef::new(erlang_module("m"), Atom::known("pair"), 2),
            params: vec![a.clone(), b.clone()],
            body: TypeExpr::Tuple {
                elements: vec![
                    TypeExpr::Var {
                        name: a,
                        anno: Anno::default(),
                    },
                    TypeExpr::Var {
                        name: b,
                        anno: Anno::default(),
                    },
                ],
                anno: Anno::default(),
            },
            anno: Anno::default(),
        };
        let printed = print_type_decl(&decl);
        assert_eq!(printed, "-type pair(A, B) :: {A, B}.\n");
    }

    // -----------------------------------------------------------------
    // print_spec_db with a populated database
    // -----------------------------------------------------------------

    #[test]
    fn print_spec_db_section_order_and_content() {
        use std::collections::{BTreeMap, BTreeSet};

        use crate::types::SpecDb;

        let m = erlang_module("m");
        let mut specs = BTreeMap::new();
        let fref = FunctionRef::new(m.clone(), Atom::known("f"), 0);
        specs.insert(
            fref.clone(),
            Spec {
                function: fref,
                clauses: vec![FunctionType {
                    args: Vec::new(),
                    result: atom_call(),
                    constraints: Vec::new(),
                    anno: Anno::default(),
                }],
                anno: Anno::default(),
            },
        );

        let mut types = BTreeMap::new();
        let tref = TypeRef::new(m.clone(), Atom::known("t"), 0);
        types.insert(
            tref.clone(),
            TypeDecl {
                kind: TypeDeclKind::Type,
                type_ref: tref,
                params: Vec::new(),
                body: integer_call(),
                anno: Anno::default(),
            },
        );

        let db = SpecDb {
            module: m,
            specs,
            types,
            callbacks: BTreeMap::new(),
            optional_callbacks: BTreeSet::new(),
            exported_types: BTreeSet::new(),
        };

        let out = print_spec_db(&db);
        // Types section comes before specs section.
        let type_pos = out.find("-type t()").expect("-type t() in output");
        let spec_pos = out.find("-spec f()").expect("-spec f() in output");
        assert!(type_pos < spec_pos, "expected -type before -spec in output");
        // No export_type / callback / optional_callbacks sections for empty sets.
        assert!(
            !out.contains("-export_type"),
            "expected no -export_type section"
        );
        assert!(
            !out.contains("-optional_callbacks"),
            "expected no -optional_callbacks section"
        );
    }

    // -----------------------------------------------------------------
    // print_spec_db emits remote-module qualifiers (regression guard)
    // -----------------------------------------------------------------

    #[test]
    fn print_spec_db_emits_local_and_remote_specs_correctly() {
        use std::collections::{BTreeMap, BTreeSet};

        use crate::types::SpecDb;

        let home = erlang_module("my_app");
        let other = erlang_module("lists");

        let local_fref = FunctionRef::new(home.clone(), Atom::known("local_fn"), 1);
        let remote_fref = FunctionRef::new(other, Atom::known("foldl"), 3);

        let mut specs = BTreeMap::new();
        specs.insert(
            local_fref.clone(),
            Spec {
                function: local_fref,
                clauses: vec![FunctionType {
                    args: vec![integer_call()],
                    result: atom_call(),
                    constraints: Vec::new(),
                    anno: Anno::default(),
                }],
                anno: Anno::default(),
            },
        );
        specs.insert(
            remote_fref.clone(),
            Spec {
                function: remote_fref,
                clauses: vec![FunctionType {
                    args: vec![integer_call(), integer_call(), integer_call()],
                    result: atom_call(),
                    constraints: Vec::new(),
                    anno: Anno::default(),
                }],
                anno: Anno::default(),
            },
        );

        let db = SpecDb {
            module: home,
            specs,
            types: BTreeMap::new(),
            callbacks: BTreeMap::new(),
            optional_callbacks: BTreeSet::new(),
            exported_types: BTreeSet::new(),
        };

        let out = print_spec_db(&db);
        let remote_lines = out
            .lines()
            .filter(|l| l.starts_with("-spec lists:foldl("))
            .count();
        let local_lines = out
            .lines()
            .filter(|l| l.starts_with("-spec local_fn("))
            .count();
        assert_eq!(
            remote_lines, 1,
            "expected exactly one remote -spec lists:foldl(, got: {out}"
        );
        assert_eq!(
            local_lines, 1,
            "expected exactly one bare local -spec local_fn(, got: {out}"
        );
    }

    // -----------------------------------------------------------------
    // print_spec_in_module: standalone helper, remote vs local target
    // -----------------------------------------------------------------

    fn simple_spec(module: ModuleRef, name: &str) -> Spec {
        Spec {
            function: FunctionRef::new(module, Atom::known(name), 1),
            clauses: vec![FunctionType {
                args: vec![integer_call()],
                result: atom_call(),
                constraints: Vec::new(),
                anno: Anno::default(),
            }],
            anno: Anno::default(),
        }
    }

    #[test]
    fn print_spec_in_module_remote_specs_carry_module_qualifier() {
        let spec = simple_spec(erlang_module("lists"), "foldl");
        let printed = print_spec_in_module(&spec, &erlang_module("my_app"));
        assert!(
            printed.starts_with("-spec lists:"),
            "expected remote -spec lists: qualifier, got: {printed}"
        );
    }

    #[test]
    fn print_spec_in_module_local_specs_omit_qualifier() {
        let spec = simple_spec(erlang_module("my_app"), "foo");
        let printed = print_spec_in_module(&spec, &erlang_module("my_app"));
        assert!(
            printed.starts_with("-spec foo("),
            "expected bare local -spec foo(, got: {printed}"
        );
        assert!(
            !printed.contains(':'),
            "expected no module qualifier in local form, got: {printed}"
        );
    }

    #[test]
    fn print_spec_standalone_always_emits_local_form() {
        // Regression guard for the legacy no-home-context entry point:
        // even when spec.function.module() differs from any plausible
        // home, the standalone print_spec strips the qualifier.
        let spec = simple_spec(erlang_module("lists"), "foldl");
        let printed = print_spec(&spec);
        assert!(
            printed.starts_with("-spec foldl("),
            "expected bare -spec foldl( from standalone print_spec, got: {printed}"
        );
        assert!(
            !printed.contains("lists:"),
            "expected no module qualifier from standalone print_spec, got: {printed}"
        );
    }
}
