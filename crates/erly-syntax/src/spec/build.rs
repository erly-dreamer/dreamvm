//! Form-list -> `SpecDb` builder.
//!
//! Consumes a `Vec<Form>` once, classifying each entry into the matching
//! [`SpecDb`] table. Duplicates and malformed payloads surface as
//! typed `SpecError`s.

use std::collections::{BTreeMap, BTreeSet};

use crate::erl_ast::{Anno, Form, FunctionType, SpecTarget, TypeExpr, TypeKind, TypeVar};
use erly_etf::Term;
use erly_symbols::{Atom, FunctionRef, ModuleRef, TypeRef};

use crate::spec::error::SpecError;
use crate::spec::types::{Callback, Spec, SpecDb, TypeDecl, TypeDeclKind};

/// See [`crate::spec::from_forms`] for the public-surface contract.
pub(crate) fn from_forms(module: ModuleRef, forms: Vec<Form>) -> Result<SpecDb, SpecError> {
    // We accumulate each table while remembering the first-seen anno
    // alongside each entry so duplicates can name both positions.
    let mut specs: BTreeMap<FunctionRef, Spec> = BTreeMap::new();
    let mut types: BTreeMap<TypeRef, TypeDecl> = BTreeMap::new();
    let mut callbacks: BTreeMap<FunctionRef, Callback> = BTreeMap::new();
    let mut exported_types: BTreeSet<TypeRef> = BTreeSet::new();
    let mut optional_callbacks: Vec<FunctionRef> = Vec::new();

    for form in forms {
        match form {
            Form::Type {
                kind,
                name,
                params,
                body,
                anno,
            } => insert_type(&module, kind, name, params, body, anno, &mut types)?,
            Form::Spec {
                target,
                name,
                arity,
                clauses,
                anno,
            } => insert_spec_or_callback(
                &module,
                target,
                name,
                arity,
                clauses,
                anno,
                &mut specs,
                &mut callbacks,
            )?,
            Form::WildAttribute { name, value, anno } => match name.as_str() {
                "export_type" => {
                    // OTP emits a `duplicated_export_type` warning for
                    // repeated entries; erly_syntax::spec is a SpecDb model, not a
                    // linter, so duplicate entries are silently deduped via
                    // BTreeSet::insert (the type is exported once, which is
                    // the correct structural result). Warning surface is
                    // deferred until a caller needs to reproduce OTP's
                    // diagnostic output.
                    decode_fa_list(&value, "export_type", &anno)?
                        .into_iter()
                        .for_each(|(n, a)| {
                            exported_types.insert(TypeRef::new(module.clone(), n, a));
                        });
                }
                "optional_callbacks" => {
                    for (n, a) in decode_fa_list(&value, "optional_callbacks", &anno)? {
                        optional_callbacks.push(FunctionRef::new(
                            module.clone(),
                            n,
                            u8_arity(a, &anno)?,
                        ));
                    }
                }
                _ => { /* unrelated wild attribute -- ignore */ }
            },
            // Other form kinds are not the crate's concern.
            Form::Module { .. }
            | Form::Export { .. }
            | Form::Import { .. }
            | Form::ImportRecord { .. }
            | Form::ExportRecord { .. }
            | Form::File { .. }
            | Form::Behaviour { .. }
            | Form::Compile { .. }
            | Form::Record { .. }
            | Form::NativeRecord { .. }
            | Form::Function { .. }
            | Form::Eof { .. } => {}
        }
    }

    // Collect optional_callbacks into a set. OTP's erl_lint::optional_cbs/3
    // (erl_lint.erl:4276-4299) only deduplicates entries within the
    // -optional_callbacks list itself. The cross-check against -callback
    // declarations is done separately in check_callback_information/1
    // (erl_lint.erl:1988-1999), called unconditionally at line 1410.
    // erly_syntax::spec is a SpecDb builder, not a linter: we accept all entries
    // and expose orphans (entries with no matching -callback) via
    // SpecDb::orphaned_optional_callbacks rather than hard-erroring here.
    let optional_set: BTreeSet<FunctionRef> = optional_callbacks.into_iter().collect();

    Ok(SpecDb {
        module,
        specs,
        types,
        callbacks,
        optional_callbacks: optional_set,
        exported_types,
    })
}

// ---------------------------------------------------------------------------
// Per-form classification
// ---------------------------------------------------------------------------

fn insert_type(
    module: &ModuleRef,
    kind: TypeKind,
    name: Atom,
    params: Vec<TypeVar>,
    body: TypeExpr,
    anno: Anno,
    types: &mut BTreeMap<TypeRef, TypeDecl>,
) -> Result<(), SpecError> {
    // OTP does not bound type arity (`erl_lint` derives the key from the
    // argument list length, and the pinned OTP compiles and exports
    // declarations past 255 parameters), and `TypeRef` carries a `u32`
    // arity, so only a parameter list past `u32` is refused.
    let arity = u32::try_from(params.len()).map_err(|_| SpecError::InvalidArity {
        actual: u32::MAX,
        anno: Box::new(anno.clone()),
    })?;
    let builtin = is_builtin_type_name(name.as_str(), arity);
    let type_ref = TypeRef::new(module.clone(), name, arity);
    let param_atoms: Vec<Atom> = params.into_iter().map(|tv| tv.name).collect();

    let decl = TypeDecl {
        kind: map_type_kind(kind),
        type_ref: type_ref.clone(),
        params: param_atoms,
        body,
        anno,
    };

    if let Some(existing) = types.get(&type_ref) {
        // OTP's erl_lint::type_def (lib/stdlib/src/erl_lint.erl:3930-3961)
        // allows redefinition of builtin types with a
        // warn_redefined_builtin_type warning rather than an error.
        // erl_internal:is_type/2 (lib/stdlib/src/erl_internal.erl:469-516)
        // is the authority on which (name, arity) pairs are builtins.
        // erly_syntax::spec is a model, not a linter; we accept the redefinition
        // silently (the second declaration wins, matching OTP's map:put
        // traversal order) and do not emit the warning -- warning surface
        // is deferred until a caller needs it.
        if builtin {
            types.insert(type_ref, decl);
            return Ok(());
        }
        return Err(SpecError::DuplicateType {
            type_ref,
            first: Box::new(existing.anno.clone()),
            second: Box::new(decl.anno),
        });
    }
    types.insert(type_ref, decl);
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn insert_spec_or_callback(
    module: &ModuleRef,
    target: SpecTarget,
    name: Atom,
    arity: u32,
    clauses: Vec<FunctionType>,
    anno: Anno,
    specs: &mut BTreeMap<FunctionRef, Spec>,
    callbacks: &mut BTreeMap<FunctionRef, Callback>,
) -> Result<(), SpecError> {
    let arity_u8 = u8_arity(arity, &anno)?;
    match target {
        SpecTarget::Local => {
            let fref = FunctionRef::new(module.clone(), name, arity_u8);
            insert_spec(fref, clauses, anno, specs)
        }
        SpecTarget::Remote { module: m } => {
            // Remote -spec keys under its explicit module, not the
            // SpecDb's home module. This is the only place a spec key's
            // ModuleRef may differ from the SpecDb's module field.
            let remote_module = ModuleRef::Erlang(m);
            let fref = FunctionRef::new(remote_module, name, arity_u8);
            insert_spec(fref, clauses, anno, specs)
        }
        SpecTarget::Callback => {
            let fref = FunctionRef::new(module.clone(), name, arity_u8);
            let cb = Callback {
                function: fref.clone(),
                clauses,
                anno,
            };
            if let Some(existing) = callbacks.get(&fref) {
                return Err(SpecError::DuplicateCallback {
                    function: fref,
                    first: Box::new(existing.anno.clone()),
                    second: Box::new(cb.anno),
                });
            }
            callbacks.insert(fref, cb);
            Ok(())
        }
    }
}

fn insert_spec(
    fref: FunctionRef,
    clauses: Vec<FunctionType>,
    anno: Anno,
    specs: &mut BTreeMap<FunctionRef, Spec>,
) -> Result<(), SpecError> {
    if let Some(existing) = specs.get(&fref) {
        return Err(SpecError::DuplicateSpec {
            function: fref,
            first: Box::new(existing.anno.clone()),
            second: Box::new(anno),
        });
    }
    let spec = Spec {
        function: fref.clone(),
        clauses,
        anno,
    };
    specs.insert(fref, spec);
    Ok(())
}

fn map_type_kind(kind: TypeKind) -> TypeDeclKind {
    match kind {
        TypeKind::Type => TypeDeclKind::Type,
        TypeKind::Opaque => TypeDeclKind::Opaque,
        TypeKind::Nominal => TypeDeclKind::Nominal,
    }
}

fn u8_arity(arity: u32, anno: &Anno) -> Result<u8, SpecError> {
    u8::try_from(arity).map_err(|_| SpecError::InvalidArity {
        actual: arity,
        anno: Box::new(anno.clone()),
    })
}

// ---------------------------------------------------------------------------
// Builtin type list
// ---------------------------------------------------------------------------

/// Returns `true` if `(name, arity)` is a predefined OTP builtin type.
///
/// Source of truth: `erl_internal:is_type/2` in OTP's `erl_internal`
/// module. The set of builtins can change between OTP versions; update
/// this list alongside fixture regeneration when bumping the supported
/// OTP range.
fn is_builtin_type_name(name: &str, arity: u32) -> bool {
    matches!(
        (name, arity),
        ("any", 0)
            | ("arity", 0)
            | ("atom", 0)
            | ("binary", 0)
            | ("bitstring", 0)
            | ("bool", 0)
            | ("boolean", 0)
            | ("byte", 0)
            | ("char", 0)
            | ("dynamic", 0)
            | ("float", 0)
            | ("function", 0)
            | ("identifier", 0)
            | ("integer", 0)
            | ("iodata", 0)
            | ("iolist", 0)
            | ("list", 0)
            | ("list", 1)
            | ("map", 0)
            | ("maybe_improper_list", 0)
            | ("maybe_improper_list", 2)
            | ("mfa", 0)
            | ("module", 0)
            | ("neg_integer", 0)
            | ("nil", 0)
            | ("no_return", 0)
            | ("node", 0)
            | ("non_neg_integer", 0)
            | ("none", 0)
            | ("nonempty_binary", 0)
            | ("nonempty_bitstring", 0)
            | ("nonempty_improper_list", 2)
            | ("nonempty_list", 0)
            | ("nonempty_list", 1)
            | ("nonempty_maybe_improper_list", 0)
            | ("nonempty_maybe_improper_list", 2)
            | ("nonempty_string", 0)
            | ("number", 0)
            | ("pid", 0)
            | ("port", 0)
            | ("pos_integer", 0)
            | ("record", 0)
            | ("reference", 0)
            | ("string", 0)
            | ("term", 0)
            | ("timeout", 0)
            | ("tuple", 0)
    )
}

// ---------------------------------------------------------------------------
// `WildAttribute` payload decoders
// ---------------------------------------------------------------------------

/// Decode the absform value of `-export_type([F/A, ...])` or
/// `-optional_callbacks([F/A, ...])`. Both attributes carry an Erlang
/// list of `{atom(), non_neg_integer()}` tuples; the proper-list tail
/// is required (the value is `Term::Nil` for an empty list).
///
/// Returns the list of `(name, arity_u8)` pairs. Non-conforming
/// payloads (improper list, wrong tuple shape, oversize arity) all
/// surface as `UnsupportedFormVariant { kind, anno }`; we use a single
/// variant rather than a precise per-shape error because the
/// concrete shape never occurs in compiler-blessed source, only in
/// hand-rolled form lists.
fn decode_fa_list(
    value: &Term,
    kind: &'static str,
    anno: &Anno,
) -> Result<Vec<(Atom, u32)>, SpecError> {
    let unsupported = || SpecError::UnsupportedFormVariant {
        kind,
        anno: Box::new(anno.clone()),
    };

    let (elements, tail) = match value {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } => (elements, tail.as_ref()),
        _ => return Err(unsupported()),
    };
    if !matches!(tail, Term::Nil) {
        return Err(unsupported());
    }

    let mut out: Vec<(Atom, u32)> = Vec::with_capacity(elements.len());
    for elem in elements {
        let parts = match elem {
            Term::Tuple(parts) if parts.len() == 2 => parts,
            _ => return Err(unsupported()),
        };
        let name = match &parts[0] {
            Term::Atom(a) => a.clone(),
            _ => return Err(unsupported()),
        };
        let arity_u32: u32 = match &parts[1] {
            Term::SmallInteger(n) => u32::from(*n),
            Term::Integer(n) if *n >= 0 => *n as u32,
            // OTP never encodes arities as BigInt -- arities are bounded by
            // MAX_ARG (255) and always arrive as SMALL_INTEGER_EXT or
            // INTEGER_EXT on the wire.  Anything else is corrupt/non-OTP.
            _ => return Err(unsupported()),
        };
        out.push((name, arity_u32));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Inline tests for `from_forms` semantics and every `SpecError` variant.
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::erl_ast::FunctionType;
    use erly_etf::Term;
    use erly_symbols::{FunctionRef, ModuleRef, TypeRef};

    fn module() -> ModuleRef {
        ModuleRef::Erlang(Atom::known("m"))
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

    fn ft_zero_arg(result: TypeExpr) -> FunctionType {
        FunctionType {
            args: Vec::new(),
            result,
            constraints: Vec::new(),
            anno: Anno::default(),
        }
    }

    // -----------------------------------------------------------------
    // Happy paths: each TypeDeclKind variant flows through
    // -----------------------------------------------------------------

    #[test]
    fn type_decl_kind_type() {
        let forms = vec![Form::Type {
            kind: TypeKind::Type,
            name: Atom::known("t"),
            params: Vec::new(),
            body: integer_call(),
            anno: Anno::new(1),
        }];
        let db = from_forms(module(), forms).unwrap();
        let key = TypeRef::new(module(), Atom::known("t"), 0);
        assert_eq!(db.types[&key].kind, TypeDeclKind::Type);
    }

    #[test]
    fn type_declaration_arity_past_255_is_keyed_and_exported() {
        // OTP derives a type's arity from its parameter list, unbounded.
        let params = (0..256)
            .map(|i| TypeVar {
                name: Atom::known(&format!("P{i}")),
            })
            .collect();
        let forms = vec![
            Form::Type {
                kind: TypeKind::Type,
                name: Atom::known("wide"),
                params,
                body: integer_call(),
                anno: Anno::new(1),
            },
            Form::WildAttribute {
                name: Atom::known("export_type"),
                value: Term::List {
                    elements: vec![Term::Tuple(vec![
                        Term::Atom(Atom::known("wide")),
                        Term::Integer(256),
                    ])],
                    tail: Box::new(Term::Nil),
                },
                anno: Anno::new(2),
            },
        ];
        let db = from_forms(module(), forms).unwrap();
        let key = TypeRef::new(module(), Atom::known("wide"), 256);
        assert!(db.types.contains_key(&key));
        assert!(db.exported_types.contains(&key));
    }

    #[test]
    fn type_decl_kind_opaque() {
        let forms = vec![Form::Type {
            kind: TypeKind::Opaque,
            name: Atom::known("h"),
            params: Vec::new(),
            body: integer_call(),
            anno: Anno::new(1),
        }];
        let db = from_forms(module(), forms).unwrap();
        let key = TypeRef::new(module(), Atom::known("h"), 0);
        assert_eq!(db.types[&key].kind, TypeDeclKind::Opaque);
    }

    #[test]
    fn type_decl_kind_nominal() {
        let forms = vec![Form::Type {
            kind: TypeKind::Nominal,
            name: Atom::known("n"),
            params: Vec::new(),
            body: integer_call(),
            anno: Anno::new(1),
        }];
        let db = from_forms(module(), forms).unwrap();
        let key = TypeRef::new(module(), Atom::known("n"), 0);
        assert_eq!(db.types[&key].kind, TypeDeclKind::Nominal);
    }

    #[test]
    fn from_forms_reuses_owned_ast_buffers() {
        let type_elements = vec![integer_call()];
        let type_elements_ptr = type_elements.as_ptr();
        let clauses = vec![ft_zero_arg(atom_call())];
        let clauses_ptr = clauses.as_ptr();
        let forms = vec![
            Form::Type {
                kind: TypeKind::Type,
                name: Atom::known("t"),
                params: Vec::new(),
                body: TypeExpr::Tuple {
                    elements: type_elements,
                    anno: Anno::default(),
                },
                anno: Anno::new(1),
            },
            Form::Spec {
                target: SpecTarget::Local,
                name: Atom::known("f"),
                arity: 0,
                clauses,
                anno: Anno::new(2),
            },
        ];

        let db = from_forms(module(), forms).unwrap();
        let type_key = TypeRef::new(module(), Atom::known("t"), 0);
        let TypeExpr::Tuple { elements, .. } = &db.types[&type_key].body else {
            panic!("type body must remain a tuple");
        };
        assert_eq!(elements.as_ptr(), type_elements_ptr);

        let spec_key = FunctionRef::new(module(), Atom::known("f"), 0);
        assert_eq!(db.specs[&spec_key].clauses.as_ptr(), clauses_ptr);
    }

    // -----------------------------------------------------------------
    // -callback flows into `callbacks`, not `specs`
    // -----------------------------------------------------------------

    #[test]
    fn callback_target_routes_to_callbacks_table() {
        let forms = vec![Form::Spec {
            target: SpecTarget::Callback,
            name: Atom::known("init"),
            arity: 0,
            clauses: vec![ft_zero_arg(atom_call())],
            anno: Anno::new(1),
        }];
        let db = from_forms(module(), forms).unwrap();
        let key = FunctionRef::new(module(), Atom::known("init"), 0);
        assert!(db.callbacks.contains_key(&key));
        assert!(db.specs.is_empty());
    }

    // -----------------------------------------------------------------
    // Remote -spec keys under its declared module, not the home module
    // -----------------------------------------------------------------

    #[test]
    fn remote_spec_keys_under_remote_module() {
        let forms = vec![Form::Spec {
            target: SpecTarget::Remote {
                module: Atom::known("other"),
            },
            name: Atom::known("f"),
            arity: 0,
            clauses: vec![ft_zero_arg(atom_call())],
            anno: Anno::new(1),
        }];
        let db = from_forms(module(), forms).unwrap();
        let remote_key =
            FunctionRef::new(ModuleRef::Erlang(Atom::known("other")), Atom::known("f"), 0);
        assert!(db.specs.contains_key(&remote_key));
    }

    // -----------------------------------------------------------------
    // -export_type / -optional_callbacks decoded from WildAttribute
    // -----------------------------------------------------------------

    fn wild_fa_list(name: &'static str, pairs: &[(&str, u8)]) -> Form {
        let elements: Vec<Term> = pairs
            .iter()
            .map(|(n, a)| Term::Tuple(vec![Term::Atom(Atom::known(n)), Term::SmallInteger(*a)]))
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
            name: Atom::known(name),
            value,
            anno: Anno::new(1),
        }
    }

    #[test]
    fn export_type_decodes_into_set() {
        let forms = vec![wild_fa_list("export_type", &[("t1", 0), ("t2", 1)])];
        let db = from_forms(module(), forms).unwrap();
        assert!(
            db.exported_types
                .contains(&TypeRef::new(module(), Atom::known("t1"), 0))
        );
        assert!(
            db.exported_types
                .contains(&TypeRef::new(module(), Atom::known("t2"), 1))
        );
    }

    #[test]
    fn optional_callbacks_decodes_when_callback_exists() {
        let forms = vec![
            Form::Spec {
                target: SpecTarget::Callback,
                name: Atom::known("opt"),
                arity: 1,
                clauses: vec![ft_zero_arg(atom_call())],
                anno: Anno::new(1),
            },
            wild_fa_list("optional_callbacks", &[("opt", 1)]),
        ];
        let db = from_forms(module(), forms).unwrap();
        let key = FunctionRef::new(module(), Atom::known("opt"), 1);
        assert!(db.optional_callbacks.contains(&key));
    }

    // -----------------------------------------------------------------
    // SpecError variants (one test each)
    // -----------------------------------------------------------------

    #[test]
    fn unsupported_form_variant_fires_on_malformed_export_type() {
        // Value is an atom, not a list of {atom, arity}.
        let forms = vec![Form::WildAttribute {
            name: Atom::known("export_type"),
            value: Term::Atom(Atom::known("oops")),
            anno: Anno::new(7),
        }];
        let err = from_forms(module(), forms).unwrap_err();
        match err {
            SpecError::UnsupportedFormVariant { kind, anno } => {
                assert_eq!(kind, "export_type");
                assert_eq!(anno.as_ref().line, 7);
            }
            other => panic!("expected UnsupportedFormVariant, got {other:?}"),
        }
    }

    #[test]
    fn duplicate_spec_fires_with_both_annos() {
        let make = |line: u32| Form::Spec {
            target: SpecTarget::Local,
            name: Atom::known("f"),
            arity: 0,
            clauses: vec![ft_zero_arg(atom_call())],
            anno: Anno::new(line),
        };
        let forms = vec![make(3), make(11)];
        let err = from_forms(module(), forms).unwrap_err();
        match err {
            SpecError::DuplicateSpec { first, second, .. } => {
                assert_eq!(first.line, 3);
                assert_eq!(second.line, 11);
            }
            other => panic!("expected DuplicateSpec, got {other:?}"),
        }
    }

    #[test]
    fn duplicate_type_fires_with_both_annos() {
        let make = |line: u32| Form::Type {
            kind: TypeKind::Type,
            name: Atom::known("t"),
            params: Vec::new(),
            body: integer_call(),
            anno: Anno::new(line),
        };
        let forms = vec![make(2), make(9)];
        let err = from_forms(module(), forms).unwrap_err();
        match err {
            SpecError::DuplicateType { first, second, .. } => {
                assert_eq!(first.line, 2);
                assert_eq!(second.line, 9);
            }
            other => panic!("expected DuplicateType, got {other:?}"),
        }
    }

    #[test]
    fn duplicate_callback_fires_with_both_annos() {
        let make = |line: u32| Form::Spec {
            target: SpecTarget::Callback,
            name: Atom::known("cb"),
            arity: 0,
            clauses: vec![ft_zero_arg(atom_call())],
            anno: Anno::new(line),
        };
        let forms = vec![make(4), make(8)];
        let err = from_forms(module(), forms).unwrap_err();
        match err {
            SpecError::DuplicateCallback { first, second, .. } => {
                assert_eq!(first.line, 4);
                assert_eq!(second.line, 8);
            }
            other => panic!("expected DuplicateCallback, got {other:?}"),
        }
    }

    #[test]
    fn invalid_arity_fires_when_spec_arity_overflows_u8() {
        let forms = vec![Form::Spec {
            target: SpecTarget::Local,
            name: Atom::known("f"),
            arity: 256,
            clauses: vec![ft_zero_arg(atom_call())],
            anno: Anno::new(5),
        }];
        let err = from_forms(module(), forms).unwrap_err();
        match err {
            SpecError::InvalidArity { actual, anno } => {
                assert_eq!(actual, 256);
                assert_eq!(anno.line, 5);
            }
            other => panic!("expected InvalidArity, got {other:?}"),
        }
    }

    // OTP's erl_lint does not check for unbound type variables.
    // Variables that appear in the body but not in the parameter list are
    // accepted without error. Only singleton_typevar (a variable that appears
    // exactly once and does not start with `_`) is flagged by OTP, and that
    // is a separate diagnostic not implemented here.

    #[test]
    fn free_var_in_type_body_is_accepted() {
        // -type t() :: X.  X is not in the params list; OTP accepts this.
        let forms = vec![Form::Type {
            kind: TypeKind::Type,
            name: Atom::known("t"),
            params: Vec::new(),
            body: TypeExpr::Var {
                name: Atom::known("X"),
                anno: Anno::default(),
            },
            anno: Anno::new(6),
        }];
        let db = from_forms(module(), forms).expect("free type var must be accepted");
        assert_eq!(db.types.len(), 1);
    }

    #[test]
    fn free_var_shared_across_type_body_is_accepted() {
        // -type t(A) :: {A, B, B}.  B is free (appears multiple times) but
        // OTP accepts this; erl_lint only warns on singletons.
        let a_var = TypeExpr::Var {
            name: Atom::known("A"),
            anno: Anno::default(),
        };
        let b_var = || TypeExpr::Var {
            name: Atom::known("B"),
            anno: Anno::default(),
        };
        let forms = vec![Form::Type {
            kind: TypeKind::Type,
            name: Atom::known("t"),
            params: vec![TypeVar {
                name: Atom::known("A"),
            }],
            body: TypeExpr::Tuple {
                elements: vec![a_var, b_var(), b_var()],
                anno: Anno::default(),
            },
            anno: Anno::new(3),
        }];
        let db = from_forms(module(), forms).expect("shared free var must be accepted");
        assert_eq!(db.types.len(), 1);
    }

    #[test]
    fn anonymous_wildcard_params_are_accepted() {
        // -opaque tree(_, _) :: undefined.  Anonymous params occur in real
        // OTP opaques (e.g. gb_trees); recording them must not error on the
        // repeated `_` name.
        let forms = vec![Form::Type {
            kind: TypeKind::Opaque,
            name: Atom::known("tree"),
            params: vec![
                TypeVar {
                    name: Atom::known("_"),
                },
                TypeVar {
                    name: Atom::known("_"),
                },
            ],
            body: TypeExpr::Atom {
                value: Atom::known("undefined"),
                anno: Anno::default(),
            },
            anno: Anno::new(8),
        }];
        let db = from_forms(module(), forms).expect("anonymous params must be accepted");
        assert_eq!(db.types.len(), 1);
    }

    // OTP allows redefinition of builtin types with a warning
    // (warn_redefined_builtin_type). erly_syntax::spec accepts the redefinition
    // silently; the second declaration wins.

    #[test]
    fn builtin_type_redefinition_is_accepted() {
        // -type boolean() :: true | false.  Redefines the builtin; OTP
        // emits warn_redefined_builtin_type but does NOT error.
        let make = |line: u32, body: TypeExpr| Form::Type {
            kind: TypeKind::Type,
            name: Atom::known("boolean"),
            params: Vec::new(),
            body,
            anno: Anno::new(line),
        };
        let true_atom = TypeExpr::Atom {
            value: Atom::known("true"),
            anno: Anno::default(),
        };
        let false_atom = TypeExpr::Atom {
            value: Atom::known("false"),
            anno: Anno::default(),
        };
        let second_body = TypeExpr::Atom {
            value: Atom::known("second"),
            anno: Anno::default(),
        };
        let first_body = TypeExpr::Union {
            variants: vec![true_atom, false_atom],
            anno: Anno::default(),
        };
        let forms = vec![make(1, first_body), make(2, second_body)];
        let db = from_forms(module(), forms).expect("builtin type redefinition must be accepted");
        // Second declaration wins (OTP's map:put traversal order).
        let key = TypeRef::new(module(), Atom::known("boolean"), 0);
        assert_eq!(db.types[&key].anno.line, 2, "second declaration should win");
    }

    #[test]
    fn non_builtin_type_duplicate_still_errors() {
        // -type my_type() :: integer().  Second -type my_type() :: atom().
        // Non-builtin duplicates must still surface DuplicateType.
        let make = |line: u32, body: TypeExpr| Form::Type {
            kind: TypeKind::Type,
            name: Atom::known("my_type"),
            params: Vec::new(),
            body,
            anno: Anno::new(line),
        };
        let forms = vec![make(5, integer_call()), make(10, atom_call())];
        let err = from_forms(module(), forms).unwrap_err();
        match err {
            SpecError::DuplicateType { first, second, .. } => {
                assert_eq!(first.line, 5);
                assert_eq!(second.line, 10);
            }
            other => panic!("expected DuplicateType, got {other:?}"),
        }
    }

    // OTP's erl_lint::check_callback_information/1 (erl_lint.erl:1988-1999)
    // emits {undefined_callback, MFA} for every -optional_callbacks entry
    // that has no matching -callback declaration. erly_syntax::spec surfaces the
    // orphaned entries via SpecDb::orphaned_optional_callbacks rather than
    // hard-erroring (we are a SpecDb builder, not a linter).

    #[test]
    fn optional_callback_without_callback_decl_is_accepted() {
        // -optional_callbacks([foo/0]) with no -callback foo/0.
        // erly_syntax::spec accepts the form and records the entry; the orphan is
        // surfaced via orphaned_optional_callbacks(), not as an error.
        let forms = vec![wild_fa_list("optional_callbacks", &[("absent", 0)])];
        let db = from_forms(module(), forms)
            .expect("optional_callback without callback must be accepted");
        let key = FunctionRef::new(module(), Atom::known("absent"), 0);
        assert!(
            db.optional_callbacks.contains(&key),
            "entry should be recorded in optional_callbacks"
        );
    }

    #[test]
    fn orphaned_optional_callback_is_surfaced() {
        // -optional_callbacks([absent/0]) with no -callback absent/0.
        // orphaned_optional_callbacks() must report it.
        let forms = vec![wild_fa_list("optional_callbacks", &[("absent", 0)])];
        let db = from_forms(module(), forms).unwrap();
        let orphans = db.orphaned_optional_callbacks();
        let key = FunctionRef::new(module(), Atom::known("absent"), 0);
        assert_eq!(orphans, vec![key], "orphaned entry must be surfaced");
    }

    #[test]
    fn non_orphaned_optional_callback_is_not_surfaced() {
        // -callback present/1 exists; -optional_callbacks([present/1]).
        // orphaned_optional_callbacks() must return empty.
        let forms = vec![
            Form::Spec {
                target: SpecTarget::Callback,
                name: Atom::known("present"),
                arity: 1,
                clauses: vec![ft_zero_arg(atom_call())],
                anno: Anno::new(1),
            },
            wild_fa_list("optional_callbacks", &[("present", 1)]),
        ];
        let db = from_forms(module(), forms).unwrap();
        assert!(
            db.orphaned_optional_callbacks().is_empty(),
            "a matched optional callback must not be reported as orphaned"
        );
    }

    // -----------------------------------------------------------------
    // Skip-and-continue: unrelated forms never affect the SpecDb.
    // -----------------------------------------------------------------

    #[test]
    fn unrelated_forms_are_silently_skipped() {
        let forms = vec![
            Form::Module {
                name: Atom::known("m"),
                anno: Anno::new(1),
            },
            Form::Export {
                entries: Vec::new(),
                anno: Anno::new(2),
            },
            Form::Function {
                name: Atom::known("f"),
                arity: 0,
                clauses: Vec::new(),
                anno: Anno::new(3),
            },
            Form::Eof {
                anno: Anno::new(99),
            },
        ];
        let db = from_forms(module(), forms).unwrap();
        assert!(db.specs.is_empty());
        assert!(db.types.is_empty());
        assert!(db.callbacks.is_empty());
        assert!(db.exported_types.is_empty());
        assert!(db.optional_callbacks.is_empty());
    }

    // -----------------------------------------------------------------
    // Empty form list
    // -----------------------------------------------------------------

    #[test]
    fn empty_form_list_produces_empty_db() {
        let db = from_forms(module(), Vec::new()).unwrap();
        assert!(db.specs.is_empty());
        assert!(db.types.is_empty());
        assert!(db.callbacks.is_empty());
        assert!(db.exported_types.is_empty());
        assert!(db.optional_callbacks.is_empty());
    }

    // -----------------------------------------------------------------
    // decode_fa_list edge cases
    // -----------------------------------------------------------------

    #[test]
    fn decode_fa_list_rejects_improper_list_tail() {
        // A list whose tail is not nil (improper list) is malformed.
        let forms = vec![Form::WildAttribute {
            name: Atom::known("export_type"),
            value: Term::List {
                elements: vec![Term::Tuple(vec![
                    Term::Atom(Atom::known("t")),
                    Term::SmallInteger(0),
                ])],
                tail: Box::new(Term::Atom(Atom::known("not_nil"))),
            },
            anno: Anno::new(1),
        }];
        let err = from_forms(module(), forms).unwrap_err();
        assert!(
            matches!(err, SpecError::UnsupportedFormVariant { kind, .. } if kind == "export_type"),
            "expected UnsupportedFormVariant for improper list tail, got {err:?}"
        );
    }

    #[test]
    fn decode_fa_list_rejects_negative_integer_arity() {
        // Term::Integer with a negative value should surface as UnsupportedFormVariant.
        let forms = vec![Form::WildAttribute {
            name: Atom::known("export_type"),
            value: Term::List {
                elements: vec![Term::Tuple(vec![
                    Term::Atom(Atom::known("t")),
                    Term::Integer(-1),
                ])],
                tail: Box::new(Term::Nil),
            },
            anno: Anno::new(1),
        }];
        let err = from_forms(module(), forms).unwrap_err();
        assert!(
            matches!(err, SpecError::UnsupportedFormVariant { kind, .. } if kind == "export_type"),
            "expected UnsupportedFormVariant for negative arity, got {err:?}"
        );
    }
}
