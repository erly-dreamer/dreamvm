//! Source-level pretty-printer for [`SpecDb`] and its components.
//!
//! Output is ASCII Erlang source. The bar (per scope doc) is
//! *structural equivalence after re-parse*, not byte-for-byte equality
//! with `erl_pp`. Whitespace, parenthesisation, and column layout are
//! this crate's choices; the meaning of the printed source is the
//! contract.
//!
//! ## Reuse of rizer-erl-ast's printer
//!
//! `rizer-erl-ast` already prints the form variants we care about
//! (`-type`, `-opaque`, `-nominal`, `-spec`, `-callback`,
//! `-export_type` / `-optional_callbacks` via the wild-attribute path).
//! Rather than duplicate ~150 lines of atom-quoting / type-expr /
//! function-type code, we construct synthetic `Form`s and call
//! `rizer_erl_ast::print_form`. For [`print_type_expr`] and
//! [`print_function_type`] we slice the result -- the wrapping form is
//! standard and the trailing `.\n` and leading prefix are stable across
//! the rizer-erl-ast printer's output.
//!
//! Per ADR 0005 / directive at chunk-start: rizer-erl-ast is not asked
//! to expose a public `print_type_expr` helper as part of this chunk.
//! That request, if it earns its place, lands as a focused rizer-erl-ast
//! follow-up rather than a piggy-back commit.

use rizer_erl_ast::{
    Anno, Form, FunctionType, SpecTarget, TypeExpr, TypeKind, TypeVar, print_form,
};
use rizer_symbols::Atom;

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
        out.push_str(&print_spec(spec));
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
pub fn print_spec(spec: &Spec) -> String {
    print_form(&Form::Spec {
        target: SpecTarget::Local,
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
/// is robust across rizer-erl-ast print-format tweaks.
pub fn print_type_expr(t: &TypeExpr) -> String {
    let placeholder: Atom = "rizer_spec_placeholder"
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
    // Format: "-type rizer_spec_placeholder() :: <body>.\n"
    let prefix = "-type rizer_spec_placeholder() :: ";
    let body_and_tail = printed
        .strip_prefix(prefix)
        .expect("rizer-erl-ast Form::Type printer changed shape");
    body_and_tail
        .strip_suffix(".\n")
        .expect("rizer-erl-ast Form::Type printer changed shape")
        .to_string()
}

/// Pretty-print a [`FunctionType`] as `(Args) -> Result [when
/// Constraints]`. No leading function name, no trailing `.\n`.
///
/// Implementation: wrap in `-spec _f<clause>.\n`, strip the wrapper.
pub fn print_function_type(ft: &FunctionType) -> String {
    let placeholder: Atom = "rizer_spec_placeholder"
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
    // Format: "-spec rizer_spec_placeholder(Args) -> Result [when ...].\n"
    let prefix = "-spec rizer_spec_placeholder";
    let body_and_tail = printed
        .strip_prefix(prefix)
        .expect("rizer-erl-ast Form::Spec printer changed shape");
    body_and_tail
        .strip_suffix(".\n")
        .expect("rizer-erl-ast Form::Spec printer changed shape")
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
/// canonical `rizer_symbols::push_atom_name` helper (ADR 0004).
fn push_atom(out: &mut String, atom: &Atom) {
    rizer_symbols::push_atom_name(out, atom.as_str());
}

// ---------------------------------------------------------------------------
// Inline tests for print round-trip stability
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use rizer_erl_ast::{FunctionType, FunctionTypeShape, ListKind, TypeConstraint, TypeExpr};
    use rizer_symbols::{Atom, FunctionRef, ModuleRef, TypeRef};

    fn atom(s: &str) -> Atom {
        s.parse().unwrap()
    }

    fn erlang_module(s: &str) -> ModuleRef {
        ModuleRef::Erlang(atom(s))
    }

    fn integer_call() -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: atom("integer"),
            args: Vec::new(),
            anno: Anno::default(),
        }
    }

    fn atom_call() -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: atom("atom"),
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
            type_ref: TypeRef::new(erlang_module("m"), atom("ints"), 0),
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
            type_ref: TypeRef::new(erlang_module("m"), atom("h"), 0),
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
            type_ref: TypeRef::new(erlang_module("m"), atom("n"), 0),
            params: Vec::new(),
            body: integer_call(),
            anno: Anno::default(),
        };
        assert_eq!(print_type_decl(&decl), "-nominal n() :: integer().\n");
    }

    #[test]
    fn print_spec_renders_local() {
        let spec = Spec {
            function: FunctionRef::new(erlang_module("m"), atom("f"), 1),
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
            function: FunctionRef::new(erlang_module("m"), atom("init"), 0),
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
                value: atom("ok"),
                anno: Anno::default(),
            },
            constraints: Vec::new(),
            anno: Anno::default(),
        };
        assert!(print_function_type(&ft).contains("fun(("));
    }

    // -----------------------------------------------------------------
    // F-0010: print_function_type with a when-clause constraint
    // -----------------------------------------------------------------

    #[test]
    fn print_function_type_with_constraints() {
        // Represents: (X) -> X when X :: integer()
        let x = atom("X");
        let constraint = TypeConstraint {
            name: atom("is_subtype"),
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
    // F-0011: print_type_decl with type parameters
    // -----------------------------------------------------------------

    #[test]
    fn print_type_decl_with_params() {
        // -type pair(A, B) :: {A, B}.
        let a = atom("A");
        let b = atom("B");
        let decl = TypeDecl {
            kind: TypeDeclKind::Type,
            type_ref: TypeRef::new(erlang_module("m"), atom("pair"), 2),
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
    // F-0013: print_spec_db with a populated database
    // -----------------------------------------------------------------

    #[test]
    fn print_spec_db_section_order_and_content() {
        use std::collections::{BTreeMap, BTreeSet};

        use crate::types::SpecDb;

        let m = erlang_module("m");
        let mut specs = BTreeMap::new();
        let fref = FunctionRef::new(m.clone(), atom("f"), 0);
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
        let tref = TypeRef::new(m.clone(), atom("t"), 0);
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
}
