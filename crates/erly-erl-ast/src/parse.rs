//! Parser entry points.
//!
//! `parse_forms` handles the complete form list; `parse_form` dispatches a
//! single form tuple.  All absform vocabulary recognised by OTP 23+ is
//! decoded; no `Unimplemented` variant is reachable from well-formed input.
//! Pretty-printing lives in [`print_module`] / [`print_form`].
//!
//! [`print_module`]: crate::print_module
//! [`print_form`]: crate::print_form

use erly_etf::Term;
use erly_symbols::Atom;

use crate::decode_helpers::{
    decode_anno, describe, expect_atom, expect_integer_i64, expect_list_proper, expect_string,
    expect_tagged_tuple, expect_tuple_arity, expect_u32_arity, parse_atom_name_term, tuple_tag,
};
use crate::error::{ParseError, ParseMarker};
use crate::form::{Form, FunRef, Module, RecordFieldDecl, SpecTarget, TypeKind, TypeVar};
use crate::parse_expr::{parse_clause, parse_expr};
use crate::parse_type::{parse_function_type, parse_type_expr};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Parse the bare form-list `Term` produced by the
/// `erl_abstract_code` Dbgi backend (surfaced by
/// `erly_beam_format::DebugInfo::Erlang.abstract_code`) into a
/// typed [`Module`].
///
/// Takes ownership of the input so the parser can move atoms and
/// `Vec`s out rather than cloning every leaf. Callers that want to
/// keep the original term clone before calling.
///
/// **No `raw_abstract_v1` wrapper at this boundary.** The Dbgi
/// chunk stores `{erl_abstract_code, {AbstrCode, CompilerOpts}}`
/// and `erly-beam-format` already pulls `AbstrCode` out as a bare
/// form list. The `{raw_abstract_v1, Forms}` shape is a `beam_lib`
/// compatibility wrapper for callers asking for the legacy
/// `abstract_code` chunk name; it never appears at this crate's
/// input boundary.
///
/// # Errors
///
/// Returns [`ParseError::ModuleAttributeMissing`] when the form list
/// has no `-module/1` attribute, and
/// [`ParseError::DuplicateModuleAttribute`] when more than one is
/// present. Any malformed form surfaces a typed [`ParseError`]
/// variant; the parser never panics on user input.
///
/// [`Module`]: crate::Module
/// [`ParseError::ModuleAttributeMissing`]: crate::ParseError::ModuleAttributeMissing
/// [`ParseError::DuplicateModuleAttribute`]: crate::ParseError::DuplicateModuleAttribute
/// [`ParseError`]: crate::ParseError
pub fn parse_forms(forms: Term) -> Result<Module, ParseError> {
    let elems = expect_list_proper(forms)?;

    let mut module_name: Option<Atom> = None;
    let mut parsed: Vec<Form> = Vec::with_capacity(elems.len());

    for elem in elems {
        let form = parse_form(elem)?;
        if let Form::Module { name, .. } = &form {
            if module_name.is_some() {
                return Err(ParseError::DuplicateModuleAttribute);
            }
            module_name = Some(name.clone());
        }
        parsed.push(form);
    }

    let name = module_name.ok_or(ParseError::ModuleAttributeMissing)?;
    Ok(Module {
        name,
        forms: parsed,
    })
}

/// Parse a single form term. Useful for tests, REPL-driven
/// exploration, and consumers that want to validate one form at a
/// time without building a full [`Module`].
pub fn parse_form(term: Term) -> Result<Form, ParseError> {
    // Dispatch on the tuple tag -- borrow the tag to avoid allocating a
    // String on every form dispatch.
    let tag_str = match tuple_tag(&term) {
        Some(t) => t.as_str(),
        None => {
            // If it's not a tagged tuple at all, describe what we got.
            return Err(ParseError::ExpectedTuple {
                got: describe(&term),
            });
        }
    };

    match tag_str {
        "attribute" => parse_attribute_form(term),
        "function" => parse_function_form(term),
        "eof" => parse_eof_form(term),
        "error" => Err(ParseError::ParseMarkerInDbgi {
            kind: ParseMarker::Error,
        }),
        "warning" => Err(ParseError::ParseMarkerInDbgi {
            kind: ParseMarker::Warning,
        }),
        other => {
            let tag_atom: Atom = other
                .parse()
                .map_err(|source| ParseError::BadAtomInForm { source })?;
            Err(ParseError::UnknownFormTag { tag: tag_atom })
        }
    }
}

// ---------------------------------------------------------------------------
// `{eof, ANNO}` form
// ---------------------------------------------------------------------------

fn parse_eof_form(term: Term) -> Result<Form, ParseError> {
    let mut rest = expect_tagged_tuple(term, "eof", 2)?;
    let anno = decode_anno(rest.remove(0))?;
    Ok(Form::Eof { anno })
}

// ---------------------------------------------------------------------------
// `{attribute, ANNO, AttrName, Value}` forms
// ---------------------------------------------------------------------------

fn parse_attribute_form(term: Term) -> Result<Form, ParseError> {
    // Shape: {attribute, ANNO, AttrName, Value}  -- 4 elements total.
    let mut rest = expect_tagged_tuple(term, "attribute", 4)?;
    // rest is [ANNO, AttrName, Value]
    let anno_term = rest.remove(0);
    let attr_name_term = rest.remove(0);
    let value_term = rest.remove(0);

    let anno = decode_anno(anno_term)?;
    let attr_name = expect_atom(attr_name_term)?;

    match attr_name.as_str() {
        "module" => parse_module_attribute(anno, value_term),
        "export" => parse_export_attribute(anno, value_term),
        "import" => parse_import_attribute(anno, value_term),
        "import_record" => parse_import_record_attribute(anno, value_term),
        "export_record" => parse_export_record_attribute(anno, value_term),
        "file" => parse_file_attribute(anno, value_term),
        "behaviour" | "behavior" => parse_behaviour_attribute(anno, attr_name, value_term),
        "compile" => Ok(Form::Compile {
            options: value_term,
            anno,
        }),
        "record" => parse_record_attribute(anno, value_term),
        "native_record" => parse_native_record_attribute(anno, value_term),
        "type" => parse_type_attribute(anno, TypeKind::Type, value_term),
        "opaque" => parse_type_attribute(anno, TypeKind::Opaque, value_term),
        "nominal" => parse_type_attribute(anno, TypeKind::Nominal, value_term),
        "spec" => parse_spec_attribute(anno, SpecTarget::Local, value_term),
        "callback" => parse_callback_attribute(anno, value_term),
        _ => {
            // Any other attribute name: pass through as WildAttribute.
            Ok(Form::WildAttribute {
                name: attr_name,
                value: value_term,
                anno,
            })
        }
    }
}

// ---------------------------------------------------------------------------
// Individual attribute parsers
// ---------------------------------------------------------------------------

/// `{attribute, ANNO, module, Mod}` -> `Form::Module`.
fn parse_module_attribute(anno: crate::anno::Anno, value: Term) -> Result<Form, ParseError> {
    let name = expect_atom(value)?;
    Ok(Form::Module { name, anno })
}

/// `{attribute, ANNO, export, [{Name, Arity}, ...]}` -> `Form::Export`.
fn parse_export_attribute(anno: crate::anno::Anno, value: Term) -> Result<Form, ParseError> {
    let elems = expect_list_proper(value)?;
    let mut entries = Vec::with_capacity(elems.len());
    for elem in elems {
        entries.push(parse_fun_ref(elem)?);
    }
    Ok(Form::Export { entries, anno })
}

/// `{attribute, ANNO, import, {Module, [{Name, Arity}, ...]}}` -> `Form::Import`.
fn parse_import_attribute(anno: crate::anno::Anno, value: Term) -> Result<Form, ParseError> {
    let mut rest = expect_tuple_arity(value, 2, "import")?;
    let mod_term = rest.remove(0);
    let list_term = rest.remove(0);

    let module = expect_atom(mod_term)?;
    let elems = expect_list_proper(list_term)?;
    let mut entries = Vec::with_capacity(elems.len());
    for elem in elems {
        entries.push(parse_fun_ref(elem)?);
    }
    Ok(Form::Import {
        module,
        entries,
        anno,
    })
}

/// `{attribute, ANNO, import_record, {Module, [Name, ...]}}`
/// -> `Form::ImportRecord`.
fn parse_import_record_attribute(anno: crate::anno::Anno, value: Term) -> Result<Form, ParseError> {
    let mut rest = expect_tuple_arity(value, 2, "import_record")?;
    let module = expect_atom(rest.remove(0))?;
    let name_terms = expect_list_proper(rest.remove(0))?;
    let mut entries = Vec::with_capacity(name_terms.len());
    for name_term in name_terms {
        entries.push(expect_atom(name_term)?);
    }
    Ok(Form::ImportRecord {
        module,
        entries,
        anno,
    })
}

/// `{attribute, ANNO, export_record, [Name, ...]}` -> `Form::ExportRecord`.
fn parse_export_record_attribute(anno: crate::anno::Anno, value: Term) -> Result<Form, ParseError> {
    let name_terms = expect_list_proper(value)?;
    let mut entries = Vec::with_capacity(name_terms.len());
    for name_term in name_terms {
        entries.push(expect_atom(name_term)?);
    }
    Ok(Form::ExportRecord { entries, anno })
}

/// `{attribute, ANNO, file, {"path", Line}}` -> `Form::File`.
fn parse_file_attribute(anno: crate::anno::Anno, value: Term) -> Result<Form, ParseError> {
    let mut elems = expect_tuple_arity(value, 2, "file")?;
    let path_term = elems.remove(0);
    let line_term = elems.remove(0);
    let path = expect_string(path_term)?;
    let line = expect_integer_i64(line_term, "file_line")?;
    Ok(Form::File { path, line, anno })
}

/// `-behaviour(M).` / `-behavior(M).` -> `Form::Behaviour`.
fn parse_behaviour_attribute(
    anno: crate::anno::Anno,
    attribute_atom: Atom,
    value: Term,
) -> Result<Form, ParseError> {
    let name = expect_atom(value)?;
    Ok(Form::Behaviour {
        name,
        attribute_atom,
        anno,
    })
}

// ---------------------------------------------------------------------------
// `{function, ANNO, Name, Arity, [Clause, ...]}` form
// ---------------------------------------------------------------------------

fn parse_function_form(term: Term) -> Result<Form, ParseError> {
    // {function, ANNO, Name, Arity, [Clause, ...]} -- 5-element tuple.
    let mut rest = expect_tagged_tuple(term, "function", 5)?;
    let anno = decode_anno(rest.remove(0))?;
    let name = expect_atom(rest.remove(0))?;
    let arity = expect_u32_arity(rest.remove(0), "function_arity")?;
    let clause_terms = expect_list_proper(rest.remove(0))?;
    let mut clauses = Vec::with_capacity(clause_terms.len());
    for c in clause_terms {
        clauses.push(parse_clause(c)?);
    }
    Ok(Form::Function {
        name,
        arity,
        clauses,
        anno,
    })
}

// ---------------------------------------------------------------------------
// `{attribute, ANNO, record, {Name, [FieldDecl, ...]}}` form
// ---------------------------------------------------------------------------

fn parse_record_attribute(anno: crate::anno::Anno, value: Term) -> Result<Form, ParseError> {
    // value is a 2-tuple: {Name, [FieldDecl, ...]}
    let mut parts = expect_tuple_arity(value, 2, "record")?;
    let name = expect_atom(parts.remove(0))?;
    let field_terms = expect_list_proper(parts.remove(0))?;
    let mut fields = Vec::with_capacity(field_terms.len());
    for ft in field_terms {
        fields.push(parse_record_field_decl(ft)?);
    }
    Ok(Form::Record { name, fields, anno })
}

/// `{attribute, ANNO, native_record, {Name, [Field, ...]}}` -> `Form::NativeRecord`.
///
/// Wire shape uses the native-record declaration tag with the same
/// field declaration vocabulary as tuple records.
fn parse_native_record_attribute(anno: crate::anno::Anno, value: Term) -> Result<Form, ParseError> {
    // value is a 2-tuple: {Name, [Field, ...]}
    let mut parts = expect_tuple_arity(value, 2, "native_record")?;
    let name = expect_atom(parts.remove(0))?;
    let field_terms = expect_list_proper(parts.remove(0))?;
    let mut fields = Vec::with_capacity(field_terms.len());
    for ft in field_terms {
        fields.push(parse_record_field_decl(ft)?);
    }
    Ok(Form::NativeRecord { name, fields, anno })
}

/// Decode one record-field declaration.
///
/// Shapes:
/// - `{record_field, ANNO, {atom, _, Name}}`
/// - `{record_field, ANNO, {atom, _, Name}, DefaultExpr}`
/// - `{typed_record_field, RecordFieldShape, FieldType}`
fn parse_record_field_decl(term: Term) -> Result<RecordFieldDecl, ParseError> {
    // Peek at the tag to decide between typed_record_field and record_field.
    let tag_str = match tuple_tag(&term) {
        Some(a) => a.as_str(),
        None => {
            return Err(ParseError::ExpectedTuple {
                got: describe(&term),
            });
        }
    };

    match tag_str {
        "typed_record_field" => {
            // {typed_record_field, RecordFieldShape, FieldType}
            let mut elems = expect_tuple_arity(term, 3, "typed_record_field")?;
            elems.remove(0); // tag
            let inner_term = elems.remove(0);
            let field_type_term = elems.remove(0);
            let field_type = Some(parse_type_expr(field_type_term)?);
            let (name, default, inner_anno) = parse_record_field_inner(inner_term)?;
            Ok(RecordFieldDecl {
                name,
                default,
                field_type,
                anno: inner_anno,
            })
        }
        "record_field" => {
            let (name, default, anno) = parse_record_field_inner(term)?;
            Ok(RecordFieldDecl {
                name,
                default,
                field_type: None,
                anno,
            })
        }
        other => {
            let tag_atom: Atom = other
                .parse()
                .map_err(|source| ParseError::BadAtomInForm { source })?;
            Err(ParseError::UnknownFormTag { tag: tag_atom })
        }
    }
}

/// Parse the `{record_field, ANNO, {atom, _, Name}}` or
/// `{record_field, ANNO, {atom, _, Name}, DefaultExpr}` inner shape.
/// Returns `(name, default, anno)`.
fn parse_record_field_inner(
    term: Term,
) -> Result<
    (
        Atom,
        Option<crate::expr::RecordFieldInit>,
        crate::anno::Anno,
    ),
    ParseError,
> {
    use crate::expr::RecordFieldInit;

    match &term {
        Term::Tuple(elems) if elems.len() == 3 => {
            // {record_field, ANNO, {atom, _, Name}} -- no default
            let mut e = if let Term::Tuple(e) = term {
                e
            } else {
                unreachable!()
            };
            e.remove(0); // "record_field" tag
            let anno = decode_anno(e.remove(0))?;
            let name = parse_atom_name_term(e.remove(0))?;
            Ok((name, None, anno))
        }
        Term::Tuple(elems) if elems.len() == 4 => {
            // {record_field, ANNO, {atom, _, Name}, DefaultExpr}
            let mut e = if let Term::Tuple(e) = term {
                e
            } else {
                unreachable!()
            };
            e.remove(0); // "record_field" tag
            let anno = decode_anno(e.remove(0))?;
            let name = parse_atom_name_term(e.remove(0))?;
            let default_expr = parse_expr(e.remove(0))?;
            let default = Some(RecordFieldInit {
                name: name.clone(),
                value: default_expr,
                anno: anno.clone(),
            });
            Ok((name, default, anno))
        }
        // A tuple, but the wrong number of elements.
        Term::Tuple(e) => Err(ParseError::WrongArity {
            expected: 3,
            got: e.len(),
            form: "record_field",
        }),
        // Not a tuple at all. Fabricating got: 0 masks the real shape;
        // ExpectedTuple carries TermDescription so consumers can diagnose.
        _ => Err(ParseError::ExpectedTuple {
            got: describe(&term),
        }),
    }
}

// ---------------------------------------------------------------------------
// `{attribute, ANNO, type | opaque, {Name, Body, [TypeVar, ...]}}` form
// ---------------------------------------------------------------------------

fn parse_type_attribute(
    anno: crate::anno::Anno,
    kind: TypeKind,
    value: Term,
) -> Result<Form, ParseError> {
    // value is a 3-tuple: {Name, Body, [TypeVar, ...]}
    let mut parts = expect_tuple_arity(value, 3, "type_decl")?;
    let name = expect_atom(parts.remove(0))?;
    let body_term = parts.remove(0);
    let params_term = parts.remove(0);

    let body = parse_type_expr(body_term)?;
    let param_terms = expect_list_proper(params_term)?;
    let mut params = Vec::with_capacity(param_terms.len());
    for pt in param_terms {
        params.push(parse_type_var(pt)?);
    }
    Ok(Form::Type {
        kind,
        name,
        params,
        body,
        anno,
    })
}

/// Decode `{var, ANNO, VarName}` into a `TypeVar`.
fn parse_type_var(term: Term) -> Result<TypeVar, ParseError> {
    let mut elems = expect_tuple_arity(term, 3, "var")?;
    let tag = expect_atom(elems.remove(0))?;
    if tag.as_str() != "var" {
        return Err(ParseError::UnknownFormTag { tag });
    }
    elems.remove(0); // ANNO
    let name = expect_atom(elems.remove(0))?;
    Ok(TypeVar { name })
}

// ---------------------------------------------------------------------------
// `{attribute, ANNO, spec, {{...}, [FunctionType, ...]}}` form
// ---------------------------------------------------------------------------

fn parse_spec_attribute(
    anno: crate::anno::Anno,
    _default_target: SpecTarget,
    value: Term,
) -> Result<Form, ParseError> {
    parse_spec_or_callback(anno, false, value)
}

fn parse_callback_attribute(anno: crate::anno::Anno, value: Term) -> Result<Form, ParseError> {
    parse_spec_or_callback(anno, true, value)
}

/// Shared decoder for `-spec` and `-callback`.
///
/// `is_callback` selects the default target when the name-spec is a
/// 2-tuple (local).  A 3-tuple name-spec (remote) is only valid for
/// `-spec`; for `-callback` we reject it with `WrongArity`.
fn parse_spec_or_callback(
    anno: crate::anno::Anno,
    is_callback: bool,
    value: Term,
) -> Result<Form, ParseError> {
    // value is a 2-tuple: {NameSpec, [FunctionType, ...]}
    let mut outer = expect_tuple_arity(value, 2, "spec")?;
    let name_spec = outer.remove(0);
    let ft_list_term = outer.remove(0);

    // Decode the name-spec tuple.
    let (target, name, arity) = match &name_spec {
        Term::Tuple(elems) if elems.len() == 2 => {
            let mut e = if let Term::Tuple(e) = name_spec {
                e
            } else {
                unreachable!()
            };
            let n = expect_atom(e.remove(0))?;
            let a = expect_u32_arity(e.remove(0), "spec_arity")?;
            let target = if is_callback {
                SpecTarget::Callback
            } else {
                SpecTarget::Local
            };
            (target, n, a)
        }
        Term::Tuple(elems) if elems.len() == 3 => {
            if is_callback {
                return Err(ParseError::WrongArity {
                    expected: 2,
                    got: 3,
                    form: "callback_name_spec",
                });
            }
            let mut e = if let Term::Tuple(e) = name_spec {
                e
            } else {
                unreachable!()
            };
            let module = expect_atom(e.remove(0))?;
            let n = expect_atom(e.remove(0))?;
            let a = expect_u32_arity(e.remove(0), "spec_arity")?;
            (SpecTarget::Remote { module }, n, a)
        }
        other => {
            return Err(ParseError::WrongArity {
                expected: 2,
                got: if let Term::Tuple(e) = other {
                    e.len()
                } else {
                    0
                },
                form: "spec_name_spec",
            });
        }
    };

    let ft_terms = expect_list_proper(ft_list_term)?;
    let mut clauses = Vec::with_capacity(ft_terms.len());
    for ft in ft_terms {
        clauses.push(parse_function_type(ft)?);
    }

    Ok(Form::Spec {
        target,
        name,
        arity,
        clauses,
        anno,
    })
}

// ---------------------------------------------------------------------------
// Shared shape: `{Name, Arity}` fun reference
// ---------------------------------------------------------------------------

fn parse_fun_ref(term: Term) -> Result<FunRef, ParseError> {
    let mut elems = expect_tuple_arity(term, 2, "fun_ref")?;
    let name = expect_atom(elems.remove(0))?;
    let arity = expect_u32_arity(elems.remove(0), "arity")?;
    Ok(FunRef { name, arity })
}
