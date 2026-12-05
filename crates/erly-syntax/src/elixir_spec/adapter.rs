//! Core adapter: `crate::elixir_dbgi` -> `crate::spec::SpecDb`.
//!
//! Every type expression routes through `erly_syntax::erl_ast`'s existing
//! parser (`parse_function_type` / `parse_type_expr`). No typespec
//! grammar is implemented here.
//!
//! ## Wire shapes (empirically confirmed)
//!
//! From the decoded [`ElixirDbgi`]:
//!
//! - `Spec.spec` = the `Exprs` list from `{{Name,Arity}, Exprs}`:
//!   a proper list of `{type,ANNO,fun|bounded_fun,...}` terms, each
//!   consumed by `parse_function_type`.
//! - `TypeDef.definition` = the body expression from `{Name,Body,[Vars]}`:
//!   a single `{type|var|...,ANNO,...}` term, consumed by `parse_type_expr`.
//! - `Callback.spec` = same shape as `Spec.spec` (Exprs list).
//!
//! `TypeDef.vars` carries the type-variable declaration list (the
//! `[Vars]` third element of `{Name, Body, [Vars]}`) in declaration order,
//! including phantom params and annotation-LHS vars. `TypeDecl::params`
//! is sourced directly from it; no body-walk reconstruction is performed.

use std::collections::{BTreeMap, BTreeSet};

use crate::elixir_dbgi::{
    Callback as DbgiCallback, ElixirDbgi, Spec as DbgiSpec, TypeDef, TypeVisibility,
};
use crate::erl_ast::{Anno, FunctionType, parse_function_type, parse_type_expr};
use crate::spec::{Callback as SpecCallback, Spec as SpecSpec, SpecDb, TypeDecl, TypeDeclKind};
use erly_etf::{Term, TermDescription, describe_term};
use erly_symbols::{Atom, FunctionRef, ModuleRef, TypeRef};

use crate::elixir_spec::error::ElixirSpecError;

/// Parse an `ElixirDbgi` value into a typed `SpecDb`.
///
/// Walks `dbgi.specs`, `dbgi.types`, and `dbgi.callbacks`; parses each
/// raw `Term` body via `erly_syntax::erl_ast`; and assembles a
/// `crate::spec::SpecDb` keyed by `FunctionRef` / `TypeRef` against the
/// Elixir module's `ModuleRef` (derived from `dbgi.module`).
///
/// When two entries share an identity (a hand-assembled `ElixirDbgi`;
/// authentic Elixir metadata cannot produce one -- the compiler
/// rejects duplicate type identities across `type` / `typep` /
/// `opaque` before emitting translated declarations, and groups spec
/// and callback overloads under one source signature), the later entry
/// wins: the maps keep the last declaration, and the exported-type and
/// optional-callback classifications are taken from the winning entry
/// rather than accumulated, so a replacement can never leave a stale
/// classification beside it.
///
/// Returns `Err(ElixirSpecError)` on any parse failure or unexpected
/// shape. Never fabricates `any()`/`nil` for unrecognised forms.
///
/// `SpecDb::optional_callbacks` is populated from `Callback.is_optional`
/// as set by the decoder via the `:optional_callbacks` attribute
/// cross-reference.
pub fn parse(dbgi: &ElixirDbgi) -> Result<SpecDb, ElixirSpecError> {
    let module = ModuleRef::from_atom(&dbgi.module);

    let mut specs: BTreeMap<FunctionRef, SpecSpec> = BTreeMap::new();
    let mut types: BTreeMap<TypeRef, TypeDecl> = BTreeMap::new();
    let mut callbacks: BTreeMap<FunctionRef, SpecCallback> = BTreeMap::new();
    let mut exported_types: BTreeSet<TypeRef> = BTreeSet::new();
    let mut optional_callbacks: BTreeSet<FunctionRef> = BTreeSet::new();

    for spec in &dbgi.specs {
        let (fref, spec_entry) = parse_spec(spec, &module)?;
        specs.insert(fref, spec_entry);
    }

    for type_def in &dbgi.types {
        let (type_ref, decl, is_exported) = parse_type_def(type_def, &module)?;
        // The maps keep the last entry per identity, so the
        // classification sets must follow the same winner: insert or
        // remove per entry, never accumulate.
        if is_exported {
            exported_types.insert(type_ref.clone());
        } else {
            exported_types.remove(&type_ref);
        }
        types.insert(type_ref, decl);
    }

    for callback in &dbgi.callbacks {
        let (fref, cb_entry) = parse_callback(callback, &module)?;
        if callback.is_optional {
            optional_callbacks.insert(fref.clone());
        } else {
            optional_callbacks.remove(&fref);
        }
        callbacks.insert(fref, cb_entry);
    }

    Ok(SpecDb {
        module,
        specs,
        types,
        callbacks,
        optional_callbacks,
        exported_types,
    })
}

// ---------------------------------------------------------------------------
// Per-kind helpers
// ---------------------------------------------------------------------------

/// Parse a single `dbgi::Spec` entry into a `(FunctionRef, crate::spec::Spec)`.
///
/// `Spec.spec` is the `Exprs` list from `{{Name,Arity}, Exprs}`, a proper
/// Erlang list of `{type,ANNO,fun|bounded_fun,...}` terms. Each element is
/// fed to `parse_function_type` in order.
fn parse_spec(
    spec: &DbgiSpec,
    module: &ModuleRef,
) -> Result<(FunctionRef, SpecSpec), ElixirSpecError> {
    let anno = Anno::new(spec.line);
    let clauses = parse_ft_list(&spec.spec, "spec", &spec.name, spec.arity)?;
    if clauses.is_empty() {
        return Err(ElixirSpecError::UnexpectedShape {
            reason: "spec Exprs list is empty",
            payload: describe_term(&spec.spec),
        });
    }
    let arity = u8_arity(spec.arity, "spec arity exceeds the OTP 255 bound")?;
    // Each decoded fixed clause has a concrete parameter count, and
    // authentic Elixir derives the header arity from those same
    // parameters (`elixir_erl.erl` emits the outer arity and the
    // clause product together). A clause whose count disagrees with
    // the declared key arity would publish a function key that the
    // clause bodies do not honour; fail loud instead.
    for clause in &clauses {
        if clause.args.len() != usize::from(arity) {
            return Err(ElixirSpecError::UnexpectedShape {
                reason: "spec clause parameter count does not match the declared arity",
                payload: TermDescription::Integer(clause.args.len() as i64),
            });
        }
    }
    let fref = FunctionRef::new(module.clone(), spec.name.clone(), arity);
    let entry = SpecSpec {
        function: fref.clone(),
        clauses,
        anno,
    };
    Ok((fref, entry))
}

/// Parse a single `dbgi::TypeDef` entry.
///
/// `TypeDef.definition` is the body `TypeExpr` term (middle element of
/// `{Name, Body, [Vars]}`). Feed it directly to `parse_type_expr`.
///
/// Returns `(TypeRef, TypeDecl, is_exported)`.
fn parse_type_def(
    td: &TypeDef,
    module: &ModuleRef,
) -> Result<(TypeRef, TypeDecl, bool), ElixirSpecError> {
    let anno = Anno::new(td.line);
    let body = parse_type_expr(&td.definition).map_err(|e| ElixirSpecError::ParseFailed {
        kind: visibility_kind_str(td.visibility),
        declaration: format!("{}/{}", td.name, td.arity),
        clause: None,
        source: Box::new(e),
    })?;

    // The decoder preserves the declaration-order var list from the
    // absform `{Name, Body, [Vars]}` third element. Use it directly: it
    // carries phantom params and annotation-LHS vars verbatim and in
    // declaration order, matching the Erlang path's contract.
    let params = td.vars.clone();

    let kind = match td.visibility {
        TypeVisibility::Type => TypeDeclKind::Type,
        TypeVisibility::Typep => TypeDeclKind::Type, // typep uses Kind::Type; exported_types controls visibility
        TypeVisibility::Opaque => TypeDeclKind::Opaque,
    };

    // The key arity and the parameter vector are one declaration
    // extent: the decoder derives `arity` from `vars.len()`, and the
    // lowering registers bodies against the parameter count while
    // callers index by the key. A hand-assembled `TypeDef` where the
    // two disagree would install the body under one extent and have
    // references resolve at the other; fail loud at the boundary.
    if td.arity as usize != td.vars.len() {
        return Err(ElixirSpecError::UnexpectedShape {
            reason: "type declaration arity does not match its parameter list",
            payload: TermDescription::Integer(i64::from(td.arity)),
        });
    }

    let arity = u8_arity(td.arity, "type arity exceeds the adapter's TypeRef bound")?;
    let type_ref = TypeRef::new(module.clone(), td.name.clone(), arity);
    let decl = TypeDecl {
        kind,
        type_ref: type_ref.clone(),
        params,
        body,
        anno,
    };
    let is_exported = matches!(td.visibility, TypeVisibility::Type | TypeVisibility::Opaque);
    Ok((type_ref, decl, is_exported))
}

/// Parse a single `dbgi::Callback` entry into a `(FunctionRef, crate::spec::Callback)`.
///
/// `Callback.spec` has the same shape as `Spec.spec` (an `Exprs` list).
/// The dbgi name and arity are retained verbatim in the `FunctionRef`
/// (authentic Elixir emits the `MACRO-` prefix and the incremented arity
/// for macrocallbacks); the `is_macro` flag only selects the
/// `macrocallback` vs `callback` error label. Callers that want the
/// logical form strip the prefix themselves.
fn parse_callback(
    cb: &DbgiCallback,
    module: &ModuleRef,
) -> Result<(FunctionRef, SpecCallback), ElixirSpecError> {
    let anno = Anno::new(cb.line);
    let kind_str: &'static str = if cb.is_macro {
        "macrocallback"
    } else {
        "callback"
    };
    let clauses = parse_ft_list(&cb.spec, kind_str, &cb.name, cb.arity)?;
    if clauses.is_empty() {
        return Err(ElixirSpecError::UnexpectedShape {
            reason: "callback Exprs list is empty",
            payload: describe_term(&cb.spec),
        });
    }
    let arity = u8_arity(cb.arity, "callback arity exceeds the OTP 255 bound")?;
    // Same fixed-clause extent check as `parse_spec`: the key arity and
    // every clause's parameter count are produced together by the
    // outer Elixir compiler (macrocallbacks include the implicit
    // caller parameter on both sides).
    for clause in &clauses {
        if clause.args.len() != usize::from(arity) {
            return Err(ElixirSpecError::UnexpectedShape {
                reason: "callback clause parameter count does not match the declared arity",
                payload: TermDescription::Integer(clause.args.len() as i64),
            });
        }
    }
    let fref = FunctionRef::new(module.clone(), cb.name.clone(), arity);
    let entry = SpecCallback {
        function: fref.clone(),
        clauses,
        anno,
    };
    Ok((fref, entry))
}

// ---------------------------------------------------------------------------
// Shared term-level helpers
// ---------------------------------------------------------------------------

/// Parse a proper `[FunctionType, ...]` list term, returning the
/// `Vec<FunctionType>`. Each element is fed to `parse_function_type`; a
/// failure names the declaration kind and key and the zero-based
/// position of the failing clause alongside the underlying parse error.
fn parse_ft_list(
    term: &Term,
    kind: &'static str,
    name: &Atom,
    arity: u32,
) -> Result<Vec<FunctionType>, ElixirSpecError> {
    let elements = match term {
        Term::List { elements, tail } => {
            if !matches!(tail.as_ref(), Term::Nil) {
                return Err(ElixirSpecError::UnexpectedShape {
                    reason: "Exprs is an improper list",
                    payload: describe_term(term),
                });
            }
            elements.as_slice()
        }
        Term::Nil => {
            // Empty list -- treat as zero clauses; callers check for empty.
            return Ok(Vec::new());
        }
        other => {
            return Err(ElixirSpecError::UnexpectedShape {
                reason: "Exprs is not a list",
                payload: describe_term(other),
            });
        }
    };

    let mut clauses = Vec::with_capacity(elements.len());
    for (position, elem) in elements.iter().enumerate() {
        let ft = parse_function_type(elem).map_err(|e| ElixirSpecError::ParseFailed {
            kind,
            declaration: format!("{name}/{arity}"),
            clause: Some(position),
            source: Box::new(e),
        })?;
        clauses.push(ft);
    }
    Ok(clauses)
}

/// Map a `TypeVisibility` to the static kind string for error messages.
fn visibility_kind_str(v: TypeVisibility) -> &'static str {
    match v {
        TypeVisibility::Type => "type",
        TypeVisibility::Typep => "typep",
        TypeVisibility::Opaque => "opaque",
    }
}

/// Convert a u32 arity to u8, failing with `UnexpectedShape` if it
/// exceeds 255.
///
/// `reason` names the limit that binds: OTP's documented 255-argument
/// bound for spec and callback arities, which mirror function arities,
/// or this adapter's `TypeRef` u8 arity bound for type declarations
/// (OTP's linter derives a type's arity from its parameter list without
/// any bound). The payload carries the offending value.
fn u8_arity(arity: u32, reason: &'static str) -> Result<u8, ElixirSpecError> {
    u8::try_from(arity).map_err(|_| ElixirSpecError::UnexpectedShape {
        reason,
        payload: TermDescription::Integer(i64::from(arity)),
    })
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use crate::erl_ast::ParseError;
    use crate::erl_ast::TypeExpr;
    use erly_etf::Term;
    use erly_symbols::Atom;

    use super::*;

    // Helper: build an integer annotation term (the ANNO slot) from a line.
    fn anno_int(line: u8) -> Term {
        Term::SmallInteger(line)
    }

    // Expected decode of a built-in `{type, Anno, Name, []}`: a `Call`
    // with no module.
    fn builtin_call(name: &str, line: u32) -> TypeExpr {
        TypeExpr::Call {
            module: None,
            name: Atom::known(name),
            args: vec![],
            anno: Anno::new(line),
        }
    }

    // {type, Anno, integer, []}
    fn term_integer_type(anno: Term) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("type")),
            anno,
            Term::Atom(Atom::known("integer")),
            Term::Nil,
        ])
    }

    // {type, Anno, atom, []}
    fn term_atom_type(anno: Term) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("type")),
            anno,
            Term::Atom(Atom::known("atom")),
            Term::Nil,
        ])
    }

    // {var, Anno, Name}
    fn term_var(anno: Term, name: &str) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("var")),
            anno,
            Term::Atom(Atom::known(name)),
        ])
    }

    // {type, Anno, boolean, []}
    fn term_boolean_type(anno: Term) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("type")),
            anno,
            Term::Atom(Atom::known("boolean")),
            Term::Nil,
        ])
    }

    // {type, Anno, product, [Args...]}
    fn term_product(anno: Term, args: Vec<Term>) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("type")),
            anno,
            Term::Atom(Atom::known("product")),
            Term::List {
                elements: args,
                tail: Box::new(Term::Nil),
            },
        ])
    }

    // {type, Anno, 'fun', [Product, Result]}
    fn term_fun_type(anno: Term, args: Vec<Term>, result: Term) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("type")),
            anno.clone(),
            Term::Atom(Atom::known("fun")),
            Term::List {
                elements: vec![term_product(anno, args), result],
                tail: Box::new(Term::Nil),
            },
        ])
    }

    // Build a proper list Term from a Vec<Term>.
    fn proper_list(items: Vec<Term>) -> Term {
        if items.is_empty() {
            Term::Nil
        } else {
            Term::List {
                elements: items,
                tail: Box::new(Term::Nil),
            }
        }
    }

    // {type, Anno, binary, []}
    fn term_binary_type(anno: Term) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("type")),
            anno,
            Term::Atom(Atom::known("binary")),
            Term::Nil,
        ])
    }

    // {type, Anno, term, []}
    fn term_term_type(anno: Term) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("type")),
            anno,
            Term::Atom(Atom::known("term")),
            Term::Nil,
        ])
    }

    // {type, Anno, tuple, [Elements...]}
    fn term_tuple_type(anno: Term, elements: Vec<Term>) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("type")),
            anno,
            Term::Atom(Atom::known("tuple")),
            proper_list(elements),
        ])
    }

    // {remote_type, Anno, [{atom,Anno,Mod}, {atom,Anno,Name}, [Args...]]}
    // The module and name components are {atom, ANNO, value} tuples, NOT bare atoms.
    fn term_remote_type(anno: Term, module: &str, name: &str, args: Vec<Term>) -> Term {
        let a = anno.clone();
        Term::Tuple(vec![
            Term::Atom(Atom::known("remote_type")),
            anno.clone(),
            proper_list(vec![
                Term::Tuple(vec![
                    Term::Atom(Atom::known("atom")),
                    a.clone(),
                    Term::Atom(Atom::known(module)),
                ]),
                Term::Tuple(vec![
                    Term::Atom(Atom::known("atom")),
                    a.clone(),
                    Term::Atom(Atom::known(name)),
                ]),
                proper_list(args),
            ]),
        ])
    }

    // {user_type, Anno, Name, [Args...]}
    fn term_user_type(anno: Term, name: &str, args: Vec<Term>) -> Term {
        Term::Tuple(vec![
            Term::Atom(Atom::known("user_type")),
            anno,
            Term::Atom(Atom::known(name)),
            proper_list(args),
        ])
    }

    // Build a dbgi Spec from a function name, arity, and Exprs list Term.
    fn dbgi_spec(name: &str, arity: u32, exprs: Term) -> crate::elixir_dbgi::Spec {
        crate::elixir_dbgi::Spec {
            name: Atom::known(name),
            arity,
            spec: exprs,
            line: 1,
        }
    }

    // Build a dbgi TypeDef from name, declaration-order var names, visibility,
    // and body Term. Arity is derived from the var list, matching the dbgi
    // invariant `vars.len() == arity`.
    fn dbgi_typedef(name: &str, vars: &[&str], vis: TypeVisibility, body: Term) -> TypeDef {
        TypeDef {
            name: Atom::known(name),
            arity: vars.len() as u32,
            vars: vars.iter().map(|v| Atom::known(v)).collect(),
            visibility: vis,
            definition: body,
            line: 1,
        }
    }

    // Build a dbgi Callback from name, arity, is_macro, and Exprs list Term.
    fn dbgi_callback(
        name: &str,
        arity: u32,
        is_macro: bool,
        exprs: Term,
    ) -> crate::elixir_dbgi::Callback {
        crate::elixir_dbgi::Callback {
            name: Atom::known(name),
            arity,
            spec: exprs,
            is_macro,
            is_optional: false,
            line: 1,
        }
    }

    // -----------------------------------------------------------------------
    // Per-kind parse tests
    // -----------------------------------------------------------------------

    #[test]
    fn parse_spec_simple() {
        // @spec my_fun(integer()) :: atom()
        // Exprs = [{type, 1, 'fun', [{type, 1, product, [{type, 1, integer, []}]}, {type, 1, atom, []}]}]
        let fun_term = term_fun_type(
            anno_int(1),
            vec![term_integer_type(anno_int(1))],
            term_atom_type(anno_int(1)),
        );
        let exprs = proper_list(vec![fun_term]);
        let spec = dbgi_spec("my_fun", 1, exprs);

        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let (fref, entry) = parse_spec(&spec, &module).expect("parse_spec must succeed");

        assert_eq!(fref.name().as_str(), "my_fun");
        assert_eq!(fref.arity(), 1);
        assert_eq!(entry.clauses.len(), 1);
        let clause = &entry.clauses[0];
        assert_eq!(clause.args.len(), 1);
        // The decoded clause preserves the declared argument and result
        // types, not just their counts.
        assert_eq!(clause.args[0], builtin_call("integer", 1));
        assert_eq!(clause.result, builtin_call("atom", 1));
    }

    #[test]
    fn parse_type_public() {
        // @type my_type :: integer()
        let body = term_integer_type(anno_int(2));
        let td = dbgi_typedef("my_type", &[], TypeVisibility::Type, body);

        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let (type_ref, decl, is_exported) =
            parse_type_def(&td, &module).expect("parse_type_def must succeed");

        assert_eq!(type_ref.name().as_str(), "my_type");
        assert_eq!(type_ref.arity(), 0);
        assert!(is_exported, "@type should be exported");
        assert_eq!(decl.kind, TypeDeclKind::Type);
        assert!(decl.params.is_empty());
        assert_eq!(decl.body, builtin_call("integer", 2));
    }

    #[test]
    fn parse_type_private() {
        // @typep priv_type :: atom()
        let body = term_atom_type(anno_int(3));
        let td = dbgi_typedef("priv_type", &[], TypeVisibility::Typep, body);

        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let (type_ref, decl, is_exported) =
            parse_type_def(&td, &module).expect("parse_type_def must succeed");

        assert!(!is_exported, "@typep should NOT be exported");
        assert_eq!(decl.kind, TypeDeclKind::Type);
        assert_eq!(type_ref.arity(), 0);
        assert_eq!(decl.body, builtin_call("atom", 3));
    }

    #[test]
    fn parse_type_opaque() {
        // @opaque token :: binary()
        let body = term_binary_type(anno_int(4));
        let td = dbgi_typedef("token", &[], TypeVisibility::Opaque, body);

        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let (type_ref, decl, is_exported) =
            parse_type_def(&td, &module).expect("parse_type_def must succeed");

        assert!(is_exported, "@opaque should be exported");
        assert_eq!(decl.kind, TypeDeclKind::Opaque);
        assert_eq!(type_ref.arity(), 0);
        assert_eq!(decl.body, builtin_call("binary", 4));
    }

    #[test]
    fn parse_type_with_param() {
        // @type wrapper(a) :: {a, integer()}
        // body = {type, 0, tuple, [{var, _, a}, {type, _, integer, []}]}
        let a = anno_int(2);
        let body = term_tuple_type(
            anno_int(2),
            vec![term_var(a.clone(), "a"), term_integer_type(a)],
        );
        let td = dbgi_typedef("wrapper", &["a"], TypeVisibility::Type, body);

        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let (type_ref, decl, _) =
            parse_type_def(&td, &module).expect("parse_type_def must succeed");

        assert_eq!(type_ref.arity(), 1);
        // Param sourced from the dbgi declaration-order var list.
        assert_eq!(decl.params.len(), 1);
        assert_eq!(decl.params[0].as_str(), "a");
    }

    #[test]
    fn parse_type_preserves_phantom_param() {
        // @type foo(_ignored) :: integer(): the phantom param never appears
        // in the body, but dbgi carries it in TypeDef.vars. params must
        // include it so they agree with the arity (regression: body-walk
        // reconstruction dropped it, yielding params=[] with arity=1).
        let body = term_integer_type(anno_int(2));
        let td = dbgi_typedef("foo", &["_ignored"], TypeVisibility::Type, body);

        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let (type_ref, decl, _) =
            parse_type_def(&td, &module).expect("parse_type_def must succeed");

        assert_eq!(type_ref.arity(), 1);
        let params: Vec<&str> = decl.params.iter().map(|p| p.as_str()).collect();
        assert_eq!(params, vec!["_ignored"]);
    }

    #[test]
    fn parse_type_preserves_annotation_lhs_var() {
        // @type t(x) :: x :: integer(): the only occurrence of x is the LHS
        // of the `::` annotation, which the body-walk never visited. The
        // dbgi var list carries it regardless.
        let a = anno_int(3);
        let ann_body = Term::Tuple(vec![
            Term::Atom(Atom::known("ann_type")),
            a.clone(),
            proper_list(vec![term_var(a.clone(), "x"), term_integer_type(a)]),
        ]);
        let td = dbgi_typedef("t", &["x"], TypeVisibility::Type, ann_body);

        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let (type_ref, decl, _) =
            parse_type_def(&td, &module).expect("parse_type_def must succeed");

        assert_eq!(type_ref.arity(), 1);
        let params: Vec<&str> = decl.params.iter().map(|p| p.as_str()).collect();
        assert_eq!(params, vec!["x"]);
    }

    #[test]
    fn parse_type_preserves_declaration_order_over_body_usage() {
        // @type m(a, b) :: {b, a}: usage order in the body is reversed.
        // params must follow declaration order [a, b], not body-first-
        // appearance order [b, a] (the old reconstruction's bug).
        let a = anno_int(4);
        let body = term_tuple_type(a.clone(), vec![term_var(a.clone(), "b"), term_var(a, "a")]);
        let td = dbgi_typedef("m", &["a", "b"], TypeVisibility::Type, body);

        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let (type_ref, decl, _) =
            parse_type_def(&td, &module).expect("parse_type_def must succeed");

        assert_eq!(type_ref.arity(), 2);
        let params: Vec<&str> = decl.params.iter().map(|p| p.as_str()).collect();
        assert_eq!(params, vec!["a", "b"]);
    }

    #[test]
    fn parse_callback_regular() {
        // @callback cb_fun(integer()) :: boolean()
        let fun_term = term_fun_type(
            anno_int(10),
            vec![term_integer_type(anno_int(10))],
            term_boolean_type(anno_int(10)),
        );
        let exprs = proper_list(vec![fun_term]);
        let cb = dbgi_callback("cb_fun", 1, false, exprs);

        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyBehaviour"));
        let (fref, entry) = parse_callback(&cb, &module).expect("parse_callback must succeed");

        assert_eq!(fref.name().as_str(), "cb_fun");
        assert!(!cb.is_macro);
        assert_eq!(entry.clauses.len(), 1);
    }

    #[test]
    fn parse_callback_macrocallback() {
        // @macrocallback mc_fun(term()) :: term()
        // Elixir emits name="MACRO-mc_fun", arity=2, is_macro=true.
        let fun_term = term_fun_type(
            anno_int(11),
            vec![term_term_type(anno_int(11)), term_term_type(anno_int(11))],
            term_term_type(anno_int(11)),
        );
        let exprs = proper_list(vec![fun_term]);
        let cb = dbgi_callback("MACRO-mc_fun", 2, true, exprs);

        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyBehaviour"));
        let (fref, entry) = parse_callback(&cb, &module).expect("macrocallback parse must succeed");

        assert_eq!(fref.name().as_str(), "MACRO-mc_fun");
        assert_eq!(fref.arity(), 2);
        assert!(cb.is_macro);
        assert_eq!(entry.clauses.len(), 1);
        // MACRO- callback has 2 args (including the implicit __CALLER__),
        // and both arguments plus the result carry the declared `term()`.
        assert_eq!(entry.clauses[0].args.len(), 2);
        assert_eq!(entry.clauses[0].args[0], builtin_call("term", 11));
        assert_eq!(entry.clauses[0].args[1], builtin_call("term", 11));
        assert_eq!(entry.clauses[0].result, builtin_call("term", 11));
    }

    #[test]
    fn parse_bounded_fun_constraint() {
        // @spec bounded(x) :: x when x: integer()
        // {type, 9, bounded_fun, [
        //   {type, 9, 'fun', [{type, 9, product, [{var, 9, x}]}, {var, 9, x}]},
        //   [{type, 9, constraint, [{atom, 9, is_subtype}, [{var, 9, x}, {type, 9, integer, []}]]}]
        // ]}
        let a = anno_int(9);
        let inner_fun = term_fun_type(
            a.clone(),
            vec![term_var(a.clone(), "x")],
            term_var(a.clone(), "x"),
        );
        let constraint = Term::Tuple(vec![
            Term::Atom(Atom::known("type")),
            a.clone(),
            Term::Atom(Atom::known("constraint")),
            proper_list(vec![
                Term::Tuple(vec![
                    Term::Atom(Atom::known("atom")),
                    a.clone(),
                    Term::Atom(Atom::known("is_subtype")),
                ]),
                proper_list(vec![term_var(a.clone(), "x"), term_integer_type(a.clone())]),
            ]),
        ]);
        let bounded_fun = Term::Tuple(vec![
            Term::Atom(Atom::known("type")),
            a.clone(),
            Term::Atom(Atom::known("bounded_fun")),
            proper_list(vec![inner_fun, proper_list(vec![constraint])]),
        ]);
        let exprs = proper_list(vec![bounded_fun]);
        let spec = dbgi_spec("bounded", 1, exprs);

        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let (_, entry) = parse_spec(&spec, &module).expect("bounded spec parse must succeed");

        assert_eq!(entry.clauses.len(), 1);
        let clause = &entry.clauses[0];
        // The bounded fun's result is the constrained var, and the
        // is_subtype constraint carries the `[Var, Type]` operands.
        assert_eq!(clause.constraints.len(), 1);
        assert_eq!(clause.constraints[0].name.as_str(), "is_subtype");
        assert_eq!(
            clause.result,
            TypeExpr::Var {
                name: Atom::known("x"),
                anno: Anno::new(9),
            }
        );
        assert_eq!(clause.constraints[0].args.len(), 2);
        assert_eq!(
            clause.constraints[0].args[0],
            TypeExpr::Var {
                name: Atom::known("x"),
                anno: Anno::new(9),
            }
        );
        assert_eq!(clause.constraints[0].args[1], builtin_call("integer", 9));
    }

    // -----------------------------------------------------------------------
    // remote_type vs user_type shape distinction
    // -----------------------------------------------------------------------

    #[test]
    fn remote_type_parsed_correctly() {
        // {remote_type, Anno, [ModAtom, NameAtom, [Args]]}
        // e.g. String.t() -> {remote_type, _, [Elixir.String, t, []]}
        let rt = term_remote_type(anno_int(5), "Elixir.String", "t", vec![]);
        let result = parse_type_expr(&rt);
        assert!(result.is_ok(), "remote_type should parse: {:?}", result);
        let expr = result.unwrap();
        match expr {
            TypeExpr::Call {
                module, name, args, ..
            } => {
                assert_eq!(
                    module.as_ref().map(Atom::as_str),
                    Some("Elixir.String"),
                    "remote_type should carry the decoded module atom"
                );
                assert_eq!(name.as_str(), "t");
                assert!(args.is_empty());
            }
            other => panic!("expected Call for remote_type, got {other:?}"),
        }
    }

    #[test]
    fn user_type_parsed_correctly() {
        // {user_type, Anno, Name, [Args]}
        // e.g. my_type() -> {user_type, _, my_type, []}
        let ut = term_user_type(anno_int(6), "my_type", vec![]);
        let result = parse_type_expr(&ut);
        assert!(result.is_ok(), "user_type should parse: {:?}", result);
        let expr = result.unwrap();
        match expr {
            TypeExpr::Call {
                module, name, args, ..
            } => {
                assert!(module.is_none(), "user_type should have no module");
                assert_eq!(name.as_str(), "my_type");
                assert!(args.is_empty());
            }
            other => panic!("expected Call for user_type, got {other:?}"),
        }
    }

    #[test]
    fn remote_type_and_user_type_do_not_confuse_each_other() {
        // Confirm remote_type (3-elem list) and user_type (args directly) parse
        // to distinct shapes: remote gets a module, user does not.
        let rt = term_remote_type(anno_int(7), "Elixir.Foo", "bar", vec![]);
        let ut = term_user_type(anno_int(7), "bar", vec![]);

        let rt_expr = parse_type_expr(&rt).expect("remote_type parse");
        let ut_expr = parse_type_expr(&ut).expect("user_type parse");

        let rt_has_module = matches!(
            &rt_expr,
            TypeExpr::Call {
                module: Some(_),
                ..
            }
        );
        let ut_has_module = matches!(
            &ut_expr,
            TypeExpr::Call {
                module: Some(_),
                ..
            }
        );

        assert!(rt_has_module, "remote_type should yield a Call with module");
        assert!(
            !ut_has_module,
            "user_type should yield a Call without module"
        );
        // They must not be equal.
        assert_ne!(rt_expr, ut_expr);
    }

    // -----------------------------------------------------------------------
    // Negative tests -- fail loud, no fabrication
    // -----------------------------------------------------------------------

    #[test]
    fn spec_with_non_list_exprs_is_error() {
        // Spec.spec must be a list; passing a bare tuple should fail.
        let not_a_list = term_fun_type(anno_int(1), vec![], term_integer_type(anno_int(1)));
        let spec = dbgi_spec("bad_spec", 0, not_a_list);
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let result = parse_spec(&spec, &module);
        assert!(result.is_err(), "non-list Exprs should fail");
        assert!(
            matches!(result, Err(ElixirSpecError::UnexpectedShape { .. })),
            "should be UnexpectedShape"
        );
    }

    #[test]
    fn spec_with_empty_exprs_is_error() {
        // Empty clause list is unexpected.
        let spec = dbgi_spec("empty_spec", 0, Term::Nil);
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let result = parse_spec(&spec, &module);
        assert!(result.is_err(), "empty Exprs should fail");
        assert!(
            matches!(result, Err(ElixirSpecError::UnexpectedShape { .. })),
            "should be UnexpectedShape for empty list"
        );
    }

    #[test]
    fn spec_with_malformed_function_type_is_error() {
        // A list element that is not a valid function-type term.
        let garbage = Term::Atom(Atom::known("not_a_function_type"));
        let exprs = proper_list(vec![garbage]);
        let spec = dbgi_spec("bad_spec", 0, exprs);
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let result = parse_spec(&spec, &module);
        assert!(result.is_err(), "malformed FunctionType should fail");
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::ParseFailed { kind: "spec", .. })
            ),
            "should be ParseFailed(spec)"
        );
    }

    #[test]
    fn type_with_malformed_body_is_error() {
        // A body that is not a valid type-expression term.
        let garbage = Term::Atom(Atom::known("not_a_type_expr"));
        let td = dbgi_typedef("bad_type", &[], TypeVisibility::Type, garbage);
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let result = parse_type_def(&td, &module);
        assert!(result.is_err(), "malformed type body should fail");
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::ParseFailed { kind: "type", .. })
            ),
            "should be ParseFailed(type)"
        );
    }

    #[test]
    fn opaque_with_malformed_body_is_error() {
        let garbage = Term::Atom(Atom::known("not_a_type_expr"));
        let td = dbgi_typedef("bad_opaque", &[], TypeVisibility::Opaque, garbage);
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let result = parse_type_def(&td, &module);
        assert!(result.is_err(), "malformed opaque body should fail");
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::ParseFailed { kind: "opaque", .. })
            ),
            "should be ParseFailed(opaque)"
        );
    }

    #[test]
    fn callback_with_empty_exprs_is_error() {
        // Zero-clause callback Exprs is unexpected (mirrors the spec path).
        let cb = dbgi_callback("empty_cb", 0, false, Term::Nil);
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyBehaviour"));
        let result = parse_callback(&cb, &module);
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::UnexpectedShape {
                    reason: "callback Exprs list is empty",
                    ..
                })
            ),
            "should be UnexpectedShape(callback Exprs list is empty), got {result:?}"
        );
    }

    #[test]
    fn spec_with_improper_exprs_list_is_error() {
        // An Exprs list whose tail is not Nil is malformed: the absform
        // contract is a proper list of FunctionType terms. The
        // `proper_list` helper always emits Nil-terminated lists, so
        // construct the improper list directly.
        let improper = Term::List {
            elements: vec![term_fun_type(
                anno_int(1),
                vec![term_integer_type(anno_int(1))],
                term_atom_type(anno_int(1)),
            )],
            tail: Box::new(Term::Atom(Atom::known("garbage_tail"))),
        };
        let spec = dbgi_spec("bad_spec", 1, improper);
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let result = parse_spec(&spec, &module);
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::UnexpectedShape {
                    reason: "Exprs is an improper list",
                    ..
                })
            ),
            "should be UnexpectedShape(Exprs is an improper list), got {result:?}"
        );
    }

    #[test]
    fn u8_arity_rejects_overflow() {
        // OTP's documented arity bound is 255; a wider value is a
        // malformed declaration, not a normal input. The dbgi DTOs carry
        // u32 arity fields (the wire width), so the public surface can
        // represent any u32; u8_arity is the choke point where every
        // parse_* path narrows to the supported declaration arity.
        // Exercise it directly instead of hand-assembling an over-wide
        // declaration just to reach the overflow branch.
        let result = u8_arity(300, "spec arity exceeds the OTP 255 bound");
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::UnexpectedShape {
                    reason: "spec arity exceeds the OTP 255 bound",
                    payload: TermDescription::Integer(300),
                })
            ),
            "should be UnexpectedShape with the bound-naming reason and the offending arity, got {result:?}"
        );
    }

    #[test]
    fn spec_with_arity_over_255_is_error() {
        // The dbgi DTO carries u32 arities, so an over-255 declaration
        // reaches the adapter; the narrowing choke point must reject it
        // with the bound-naming diagnostic.
        let fun_term = term_fun_type(
            anno_int(1),
            vec![term_integer_type(anno_int(1))],
            term_atom_type(anno_int(1)),
        );
        let spec = dbgi_spec("big", 300, proper_list(vec![fun_term]));
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let result = parse_spec(&spec, &module);
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::UnexpectedShape {
                    reason: "spec arity exceeds the OTP 255 bound",
                    payload: TermDescription::Integer(300),
                })
            ),
            "expected the bound-naming arity error, got {result:?}"
        );
    }

    #[test]
    fn callback_with_arity_over_255_is_error() {
        // Callback arities mirror function arities, so OTP's
        // 255-argument bound applies; the diagnostic names it.
        let fun_term = term_fun_type(anno_int(1), vec![], term_atom_type(anno_int(1)));
        let cb = dbgi_callback("big", 300, false, proper_list(vec![fun_term]));
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyBehaviour"));
        let result = parse_callback(&cb, &module);
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::UnexpectedShape {
                    reason: "callback arity exceeds the OTP 255 bound",
                    payload: TermDescription::Integer(300),
                })
            ),
            "expected the bound-naming arity error, got {result:?}"
        );
    }

    #[test]
    fn type_with_arity_over_255_is_error() {
        // OTP derives a type's arity from its parameter list without a
        // bound (`erl_lint`'s type_def takes `Arity = length(Args)`), so
        // the 256-arity declaration here is well-formed OTP input; it is
        // this adapter's TypeRef arity bound that rejects it, and the
        // diagnostic names that limit rather than an OTP bound.
        let vars: Vec<String> = (0..256).map(|i| format!("v{i}")).collect();
        let var_refs: Vec<&str> = vars.iter().map(String::as_str).collect();
        let td = dbgi_typedef(
            "big",
            &var_refs,
            TypeVisibility::Type,
            term_integer_type(anno_int(1)),
        );
        assert_eq!(td.arity, 256);
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let result = parse_type_def(&td, &module);
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::UnexpectedShape {
                    reason: "type arity exceeds the adapter's TypeRef bound",
                    payload: TermDescription::Integer(256),
                })
            ),
            "expected the TypeRef-bound arity error, got {result:?}"
        );
    }

    #[test]
    fn spec_clause_error_carries_declaration_key_and_clause_position() {
        // Two specs with different names and the same malformed clause
        // must be distinguishable, and moving that clause within a spec
        // must move the error with it: ParseFailed carries the
        // declaration key and the zero-based clause position while
        // retaining the typed parse error as its source.
        let garbage = Term::Atom(Atom::known("not_a_function_type"));
        let good = term_fun_type(anno_int(1), vec![], term_atom_type(anno_int(1)));
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));

        let alpha = dbgi_spec("alpha", 1, proper_list(vec![garbage.clone(), good.clone()]));
        let beta = dbgi_spec("beta", 1, proper_list(vec![good, garbage]));

        for (err, expected_key, expected_clause) in [
            (
                parse_spec(&alpha, &module).unwrap_err(),
                "alpha/1",
                Some(0usize),
            ),
            (parse_spec(&beta, &module).unwrap_err(), "beta/1", Some(1)),
        ] {
            let msg = err.to_string();
            match err {
                ElixirSpecError::ParseFailed {
                    kind,
                    declaration,
                    clause,
                    source,
                } => {
                    assert_eq!(kind, "spec");
                    assert_eq!(declaration, expected_key);
                    assert_eq!(clause, expected_clause);
                    assert!(
                        matches!(*source, ParseError::ExpectedTuple { .. }),
                        "the typed parse error must stay attached as the source"
                    );
                    assert!(
                        msg.contains(expected_key)
                            && msg.contains(&format!("clause {}", expected_clause.unwrap())),
                        "Display should name the declaration key and clause position: {msg}"
                    );
                }
                other => panic!("expected ParseFailed, got {other:?}"),
            }
        }
    }

    #[test]
    fn callback_with_malformed_exprs_is_error() {
        let garbage = Term::Atom(Atom::known("not_a_function_type"));
        let exprs = proper_list(vec![garbage]);
        let cb = dbgi_callback("bad_cb", 0, false, exprs);
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyBehaviour"));
        let result = parse_callback(&cb, &module);
        assert!(result.is_err(), "malformed callback Exprs should fail");
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::ParseFailed {
                    kind: "callback",
                    ..
                })
            ),
            "should be ParseFailed(callback)"
        );
    }

    #[test]
    fn macrocallback_with_malformed_exprs_is_error() {
        let garbage = Term::Atom(Atom::known("not_a_function_type"));
        let exprs = proper_list(vec![garbage]);
        let cb = dbgi_callback("MACRO-bad_cb", 0, true, exprs);
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyBehaviour"));
        let result = parse_callback(&cb, &module);
        assert!(result.is_err(), "malformed macrocallback Exprs should fail");
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::ParseFailed {
                    kind: "macrocallback",
                    ..
                })
            ),
            "should be ParseFailed(macrocallback)"
        );
    }

    // -----------------------------------------------------------------------
    // optional_callbacks wiring
    // -----------------------------------------------------------------------

    // Build a dbgi Callback with explicit is_optional.
    fn dbgi_callback_optional(
        name: &str,
        arity: u32,
        is_macro: bool,
        is_optional: bool,
        exprs: Term,
    ) -> crate::elixir_dbgi::Callback {
        crate::elixir_dbgi::Callback {
            name: Atom::known(name),
            arity,
            spec: exprs,
            is_macro,
            is_optional,
            line: 1,
        }
    }

    /// Build a minimal `ElixirDbgi` for unit tests: only `module` and
    /// `callbacks` are meaningful; everything else is empty / inert.
    fn minimal_dbgi(
        module_name: &str,
        callbacks: Vec<crate::elixir_dbgi::Callback>,
    ) -> crate::elixir_dbgi::ElixirDbgi {
        crate::elixir_dbgi::ElixirDbgi {
            module: Atom::known(module_name),
            version: Atom::known("elixir_v1"),
            definitions: vec![],
            attributes: vec![],
            struct_def: None,
            specs: vec![],
            types: vec![],
            callbacks,
            compile_opts: Term::Nil,
            anno: Term::SmallInteger(1),
            file: None,
            relative_file: None,
            deprecated: vec![],
            defines_behaviour: true,
            impls: vec![],
            after_verify: vec![],
            unreachable: vec![],
        }
    }

    #[test]
    fn optional_callbacks_populated_from_is_optional() {
        // Behaviour with two callbacks: opt_cb/1 is optional, req_cb/0 is not.
        let fun_one_arg = term_fun_type(
            anno_int(20),
            vec![term_integer_type(anno_int(20))],
            term_boolean_type(anno_int(20)),
        );
        let fun_no_arg = term_fun_type(anno_int(21), vec![], term_atom_type(anno_int(21)));

        let cb_optional =
            dbgi_callback_optional("opt_cb", 1, false, true, proper_list(vec![fun_one_arg]));
        let cb_required =
            dbgi_callback_optional("req_cb", 0, false, false, proper_list(vec![fun_no_arg]));

        let dbgi = minimal_dbgi("Elixir.MyOptBehaviour", vec![cb_optional, cb_required]);
        let db = parse(&dbgi).expect("parse must succeed");

        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyOptBehaviour"));
        let opt_ref = FunctionRef::new(module.clone(), Atom::known("opt_cb"), 1);
        let req_ref = FunctionRef::new(module, Atom::known("req_cb"), 0);

        assert!(
            db.optional_callbacks.contains(&opt_ref),
            "opt_cb/1 should be in optional_callbacks"
        );
        assert!(
            !db.optional_callbacks.contains(&req_ref),
            "req_cb/0 must NOT be in optional_callbacks"
        );
        // Both callbacks are still in the callbacks map.
        assert!(db.callbacks.contains_key(&opt_ref));
        assert!(db.callbacks.contains_key(&req_ref));
    }

    #[test]
    fn optional_callbacks_empty_when_none_marked() {
        // No callback has is_optional = true; the set must be empty.
        let fun_term = term_fun_type(
            anno_int(30),
            vec![term_integer_type(anno_int(30))],
            term_atom_type(anno_int(30)),
        );
        let cb = dbgi_callback("plain_cb", 1, false, proper_list(vec![fun_term]));

        let dbgi = minimal_dbgi("Elixir.PlainBehaviour", vec![cb]);
        let db = parse(&dbgi).expect("parse must succeed");
        assert!(
            db.optional_callbacks.is_empty(),
            "no optional callbacks expected"
        );
    }

    // ---------------------------------------------------------------------------
    // Duplicate-identity replacement: classifications follow the winner
    // ---------------------------------------------------------------------------

    #[test]
    fn duplicate_type_replacement_updates_export_classification() {
        // Same type identity twice: first exported (@type), then private
        // (@typep). The winning (last) entry is not exported, so the
        // exported-type set must be empty -- the positive insert from the
        // replaced entry may not linger.
        let body = term_integer_type(anno_int(1));
        let first = dbgi_typedef("t", &[], TypeVisibility::Type, body.clone());
        let second = TypeDef {
            visibility: TypeVisibility::Typep,
            ..dbgi_typedef("t", &[], TypeVisibility::Type, body)
        };
        let dbgi = minimal_dbgi("Elixir.MyMod", vec![]);
        let dbgi = crate::elixir_dbgi::ElixirDbgi {
            types: vec![first, second],
            ..dbgi
        };
        let db = parse(&dbgi).expect("parse must succeed");
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let type_ref = TypeRef::new(module, Atom::known("t"), 0);
        assert!(
            !db.exported_types.contains(&type_ref),
            "a replaced exported type must not stay in exported_types, got {:?}",
            db.exported_types
        );
        assert!(
            db.types.contains_key(&type_ref),
            "the winner stays registered"
        );
    }

    #[test]
    fn duplicate_type_replacement_gains_export_classification() {
        // Reverse order: private first, exported last -- the winner must
        // appear in exported_types.
        let body = term_integer_type(anno_int(1));
        let first = dbgi_typedef("t", &[], TypeVisibility::Typep, body.clone());
        let second = dbgi_typedef("t", &[], TypeVisibility::Type, body);
        let dbgi = crate::elixir_dbgi::ElixirDbgi {
            types: vec![first, second],
            ..minimal_dbgi("Elixir.MyMod", vec![])
        };
        let db = parse(&dbgi).expect("parse must succeed");
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let type_ref = TypeRef::new(module, Atom::known("t"), 0);
        assert!(
            db.exported_types.contains(&type_ref),
            "the winning exported entry must be classified, got {:?}",
            db.exported_types
        );
    }

    #[test]
    fn duplicate_callback_replacement_updates_optional_classification() {
        // Same callback identity twice: first optional, then required.
        // optional_callbacks must reflect the winner (not optional).
        let fun_term = term_fun_type(
            anno_int(20),
            vec![term_integer_type(anno_int(20))],
            term_boolean_type(anno_int(20)),
        );
        let first =
            dbgi_callback_optional("cb", 1, false, true, proper_list(vec![fun_term.clone()]));
        let second = dbgi_callback_optional("cb", 1, false, false, proper_list(vec![fun_term]));
        let dbgi = crate::elixir_dbgi::ElixirDbgi {
            callbacks: vec![first, second],
            ..minimal_dbgi("Elixir.MyMod", vec![])
        };
        let db = parse(&dbgi).expect("parse must succeed");
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let fref = FunctionRef::new(module, Atom::known("cb"), 1);
        assert!(
            !db.optional_callbacks.contains(&fref),
            "a replaced optional callback must not stay optional, got {:?}",
            db.optional_callbacks
        );
        assert!(db.callbacks.contains_key(&fref));
    }

    // ---------------------------------------------------------------------------
    // Fixed-clause extent checks
    // ---------------------------------------------------------------------------

    #[test]
    fn spec_clause_arity_mismatch_is_error() {
        // Key arity 1 but the clause has two parameters: authentic Elixir
        // derives both from the same arguments, so this shape is malformed
        // and must fail loud rather than publish a key its clause does not
        // honour.
        let fun_term = term_fun_type(
            anno_int(1),
            vec![term_integer_type(anno_int(1)), term_atom_type(anno_int(1))],
            term_atom_type(anno_int(1)),
        );
        let spec = dbgi_spec("two_arg", 1, proper_list(vec![fun_term]));
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let result = parse_spec(&spec, &module);
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::UnexpectedShape {
                    reason: "spec clause parameter count does not match the declared arity",
                    ..
                })
            ),
            "expected the clause-extent error, got {result:?}"
        );
    }

    #[test]
    fn callback_clause_arity_mismatch_is_error() {
        let fun_term = term_fun_type(anno_int(1), vec![], term_atom_type(anno_int(1)));
        let cb = dbgi_callback("no_arg", 2, false, proper_list(vec![fun_term]));
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyBehaviour"));
        let result = parse_callback(&cb, &module);
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::UnexpectedShape {
                    reason: "callback clause parameter count does not match the declared arity",
                    ..
                })
            ),
            "expected the clause-extent error, got {result:?}"
        );
    }

    #[test]
    fn typedef_arity_extent_mismatch_is_error() {
        // TypeDef declares arity 2 but carries one var: the decoder derives
        // arity from vars.len(), so this hand-assembled split would install
        // the body under one extent and resolve references at the other.
        let body = term_integer_type(anno_int(1));
        let td = TypeDef {
            arity: 2,
            ..dbgi_typedef("split", &["a"], TypeVisibility::Type, body)
        };
        let module = ModuleRef::from_atom(&Atom::known("Elixir.MyMod"));
        let result = parse_type_def(&td, &module);
        assert!(
            matches!(
                result,
                Err(ElixirSpecError::UnexpectedShape {
                    reason: "type declaration arity does not match its parameter list",
                    ..
                })
            ),
            "expected the extent error, got {result:?}"
        );
    }
}
