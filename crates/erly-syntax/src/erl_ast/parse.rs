//! Parser entry points.
//!
//! `parse_forms` handles the complete form list; `parse_form` dispatches a
//! single form tuple.  All absform vocabulary recognised by OTP 23+ is
//! decoded; no `Unimplemented` variant is reachable from well-formed input.
//! Pretty-printing lives in [`print_module`] / [`print_form`].
//!
//! [`print_module`]: crate::erl_ast::print_module
//! [`print_form`]: crate::erl_ast::print_form

use erly_etf::Term;
use erly_symbols::Atom;

use crate::erl_ast::decode_helpers::{
    decode_anno, describe, expect_atom, expect_integer_i64, expect_list_proper, expect_string,
    expect_tagged_tuple, expect_tuple_arity, expect_u32_arity, parse_atom_name_term, tuple_tag,
};
use crate::erl_ast::error::{ParseError, ParseMarker};
use crate::erl_ast::expr::RecordFieldInitName;
use crate::erl_ast::form::{Form, FunRef, Module, RecordFieldDecl, SpecTarget, TypeKind, TypeVar};
use crate::erl_ast::parse_expr::{parse_clause, parse_expr};
use crate::erl_ast::parse_type::{parse_function_type, parse_type_expr};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Parse the bare form-list `Term` produced by the
/// `erl_abstract_code` Dbgi backend (surfaced by
/// `erly_beam::DebugInfo::Erlang.abstract_code`) into a
/// typed [`Module`].
///
/// Takes ownership of the input so the parser can move atoms and
/// `Vec`s out rather than cloning every leaf. Callers that want to
/// keep the original term clone before calling.
///
/// **No `raw_abstract_v1` wrapper at this boundary.** The Dbgi
/// chunk stores `{erl_abstract_code, {AbstrCode, CompilerOpts}}`
/// and `erly-beam` already pulls `AbstrCode` out as a bare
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
/// variant; the parser never panics on user input. Expressions or types
/// nested deeper than [`MAX_NESTING_DEPTH`](crate::MAX_NESTING_DEPTH)
/// return [`ParseError::NestingTooDeep`], and a list longer than
/// [`MAX_LIST_LENGTH`](crate::MAX_LIST_LENGTH) returns
/// [`ParseError::ListTooLong`]. Parsing, and printing or dropping the
/// result, recurse per nesting level and need a
/// [`READER_STACK_SIZE`](crate::READER_STACK_SIZE) stack at those bounds.
///
/// [`ParseError::ListTooLong`]: crate::erl_ast::ParseError::ListTooLong
/// [`Module`]: crate::erl_ast::Module
/// [`ParseError::NestingTooDeep`]: crate::erl_ast::ParseError::NestingTooDeep
/// [`ParseError::ModuleAttributeMissing`]: crate::erl_ast::ParseError::ModuleAttributeMissing
/// [`ParseError::DuplicateModuleAttribute`]: crate::erl_ast::ParseError::DuplicateModuleAttribute
/// [`ParseError`]: crate::erl_ast::ParseError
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
/// exploration, and callers that want to validate one form at a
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
        _ => {
            // `term` is still owned in this arm: take the validated tag
            // atom directly instead of re-parsing the borrowed string.
            let tag = tuple_tag(&term)
                .expect("dispatch matched a tagged tuple above")
                .clone();
            Err(ParseError::UnknownFormTag { tag })
        }
    }
}

// ---------------------------------------------------------------------------
// `{eof, ANNO}` form
// ---------------------------------------------------------------------------

fn parse_eof_form(term: Term) -> Result<Form, ParseError> {
    let mut rest = expect_tagged_tuple(term, "eof", 2)?;
    let anno = decode_anno(rest.next_field())?;
    Ok(Form::Eof { anno })
}

// ---------------------------------------------------------------------------
// `{attribute, ANNO, AttrName, Value}` forms
// ---------------------------------------------------------------------------

fn parse_attribute_form(term: Term) -> Result<Form, ParseError> {
    // Shape: {attribute, ANNO, AttrName, Value}  -- 4 elements total.
    let mut rest = expect_tagged_tuple(term, "attribute", 4)?;
    // rest is [ANNO, AttrName, Value]
    let anno_term = rest.next_field();
    let attr_name_term = rest.next_field();
    let value_term = rest.next_field();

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
        "spec" => parse_spec_attribute(anno, value_term),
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
fn parse_module_attribute(
    anno: crate::erl_ast::anno::Anno,
    value: Term,
) -> Result<Form, ParseError> {
    let name = expect_atom(value)?;
    Ok(Form::Module { name, anno })
}

/// `{attribute, ANNO, export, [{Name, Arity}, ...]}` -> `Form::Export`.
fn parse_export_attribute(
    anno: crate::erl_ast::anno::Anno,
    value: Term,
) -> Result<Form, ParseError> {
    let elems = expect_list_proper(value)?;
    let mut entries = Vec::with_capacity(elems.len());
    for elem in elems {
        entries.push(parse_fun_ref(elem)?);
    }
    Ok(Form::Export { entries, anno })
}

/// `{attribute, ANNO, import, {Module, [{Name, Arity}, ...]}}` -> `Form::Import`.
fn parse_import_attribute(
    anno: crate::erl_ast::anno::Anno,
    value: Term,
) -> Result<Form, ParseError> {
    let mut rest = expect_tuple_arity(value, 2, "import")?;
    let mod_term = rest.next_field();
    let list_term = rest.next_field();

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
fn parse_import_record_attribute(
    anno: crate::erl_ast::anno::Anno,
    value: Term,
) -> Result<Form, ParseError> {
    let mut rest = expect_tuple_arity(value, 2, "import_record")?;
    let module = expect_atom(rest.next_field())?;
    let name_terms = expect_list_proper(rest.next_field())?;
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
fn parse_export_record_attribute(
    anno: crate::erl_ast::anno::Anno,
    value: Term,
) -> Result<Form, ParseError> {
    let name_terms = expect_list_proper(value)?;
    let mut entries = Vec::with_capacity(name_terms.len());
    for name_term in name_terms {
        entries.push(expect_atom(name_term)?);
    }
    Ok(Form::ExportRecord { entries, anno })
}

/// `{attribute, ANNO, file, {"path", Line}}` -> `Form::File`.
fn parse_file_attribute(anno: crate::erl_ast::anno::Anno, value: Term) -> Result<Form, ParseError> {
    let mut elems = expect_tuple_arity(value, 2, "file")?;
    let path_term = elems.next_field();
    let line_term = elems.next_field();
    let path = expect_string(path_term)?;
    let line = expect_integer_i64(&line_term, "file_line")?;
    Ok(Form::File { path, line, anno })
}

/// `-behaviour(M).` / `-behavior(M).` -> `Form::Behaviour`.
fn parse_behaviour_attribute(
    anno: crate::erl_ast::anno::Anno,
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
    let anno = decode_anno(rest.next_field())?;
    let name = expect_atom(rest.next_field())?;
    let arity = expect_u32_arity(&rest.next_field(), "function_arity")?;
    let clause_terms = expect_list_proper(rest.next_field())?;
    if clause_terms.is_empty() {
        return Err(ParseError::ExpectedNonEmptyList { form: "function" });
    }
    let mut clauses = Vec::with_capacity(clause_terms.len());
    for c in clause_terms {
        let clause = parse_clause(c)?;
        // The declared arity fixes every clause head length; a clause
        // with a different pattern count is malformed absform.
        if clause.patterns.len() != arity as usize {
            return Err(ParseError::WrongArity {
                expected: arity as usize,
                expected_alt: None,
                got: clause.patterns.len(),
                form: "function_clause",
            });
        }
        clauses.push(clause);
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

fn parse_record_attribute(
    anno: crate::erl_ast::anno::Anno,
    value: Term,
) -> Result<Form, ParseError> {
    // value is a 2-tuple: {Name, [FieldDecl, ...]}
    let mut parts = expect_tuple_arity(value, 2, "record")?;
    let name = expect_atom(parts.next_field())?;
    let field_terms = expect_list_proper(parts.next_field())?;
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
fn parse_native_record_attribute(
    anno: crate::erl_ast::anno::Anno,
    value: Term,
) -> Result<Form, ParseError> {
    // value is a 2-tuple: {Name, [Field, ...]}
    let mut parts = expect_tuple_arity(value, 2, "native_record")?;
    let name = expect_atom(parts.next_field())?;
    let field_terms = expect_list_proper(parts.next_field())?;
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
            elems.next_field(); // tag
            let inner_term = elems.next_field();
            let field_type_term = elems.next_field();
            let field_type = Some(parse_type_expr(&field_type_term)?);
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
        _ => {
            // `term` is still owned in this arm: take the validated tag
            // atom directly instead of re-parsing the borrowed string.
            let tag = tuple_tag(&term)
                .expect("dispatch matched a tagged tuple above")
                .clone();
            Err(ParseError::UnknownFormTag { tag })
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
        Option<crate::erl_ast::expr::RecordFieldInit>,
        crate::erl_ast::anno::Anno,
    ),
    ParseError,
> {
    use crate::erl_ast::expr::RecordFieldInit;

    match &term {
        Term::Tuple(elems) if elems.len() == 3 => {
            // {record_field, ANNO, {atom, _, Name}} -- no default
            let mut e = expect_tagged_tuple(term, "record_field", 3)?;
            let anno = decode_anno(e.next_field())?;
            let name = parse_atom_name_term(e.next_field())?;
            Ok((name, None, anno))
        }
        Term::Tuple(elems) if elems.len() == 4 => {
            // {record_field, ANNO, {atom, _, Name}, DefaultExpr}
            let mut e = expect_tagged_tuple(term, "record_field", 4)?;
            let anno = decode_anno(e.next_field())?;
            let name = parse_atom_name_term(e.next_field())?;
            let default_expr = parse_expr(e.next_field())?;
            let default = Some(RecordFieldInit {
                name: RecordFieldInitName::Named(name.clone()),
                value: default_expr,
                anno: anno.clone(),
            });
            Ok((name, default, anno))
        }
        // A tuple, but the wrong number of elements.
        Term::Tuple(e) => Err(ParseError::WrongArity {
            expected: 3,
            expected_alt: None,
            got: e.len(),
            form: "record_field",
        }),
        // Not a tuple at all. Fabricating got: 0 masks the real shape;
        // ExpectedTuple carries TermDescription so callers can diagnose.
        _ => Err(ParseError::ExpectedTuple {
            got: describe(&term),
        }),
    }
}

// ---------------------------------------------------------------------------
// `{attribute, ANNO, type | opaque, {Name, Body, [TypeVar, ...]}}` form
// ---------------------------------------------------------------------------

fn parse_type_attribute(
    anno: crate::erl_ast::anno::Anno,
    kind: TypeKind,
    value: Term,
) -> Result<Form, ParseError> {
    // value is a 3-tuple: {Name, Body, [TypeVar, ...]}
    let mut parts = expect_tuple_arity(value, 3, "type_decl")?;
    let name = expect_atom(parts.next_field())?;
    let body_term = parts.next_field();
    let params_term = parts.next_field();

    let body = parse_type_expr(&body_term)?;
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
    let tag = expect_atom(elems.next_field())?;
    if tag.as_str() != "var" {
        return Err(ParseError::UnknownFormTag { tag });
    }
    elems.next_field(); // ANNO
    let name = expect_atom(elems.next_field())?;
    Ok(TypeVar { name })
}

// ---------------------------------------------------------------------------
// `{attribute, ANNO, spec, {{...}, [FunctionType, ...]}}` form
// ---------------------------------------------------------------------------

fn parse_spec_attribute(anno: crate::erl_ast::anno::Anno, value: Term) -> Result<Form, ParseError> {
    parse_spec_or_callback(anno, false, value)
}

fn parse_callback_attribute(
    anno: crate::erl_ast::anno::Anno,
    value: Term,
) -> Result<Form, ParseError> {
    parse_spec_or_callback(anno, true, value)
}

/// Shared decoder for `-spec` and `-callback`.
///
/// `is_callback` selects the default target when the name-spec is a
/// 2-tuple (local).  A 3-tuple name-spec (remote) is only valid for
/// `-spec`; for `-callback` we reject it with `WrongArity`.
fn parse_spec_or_callback(
    anno: crate::erl_ast::anno::Anno,
    is_callback: bool,
    value: Term,
) -> Result<Form, ParseError> {
    // Structured-error labels name the declaration actually being read,
    // so a malformed -callback never reports itself as a spec.
    let (form_label, name_label, arity_label) = if is_callback {
        ("callback", "callback_name", "callback_arity")
    } else {
        ("spec", "spec_name", "spec_arity")
    };

    // value is a 2-tuple: {NameSpec, [FunctionType, ...]}
    let mut outer = expect_tuple_arity(value, 2, form_label)?;
    let name_spec = outer.next_field();
    let ft_list_term = outer.next_field();

    // Decode the name-spec tuple.
    let (target, name, arity) = match &name_spec {
        Term::Tuple(elems) if elems.len() == 2 => {
            let mut e = expect_tuple_arity(name_spec, 2, name_label)?;
            let n = expect_atom(e.next_field())?;
            let a = expect_u32_arity(&e.next_field(), arity_label)?;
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
                    expected_alt: None,
                    got: 3,
                    form: "callback_name_spec",
                });
            }
            let mut e = expect_tuple_arity(name_spec, 3, "spec_name")?;
            let module = expect_atom(e.next_field())?;
            let n = expect_atom(e.next_field())?;
            let a = expect_u32_arity(&e.next_field(), arity_label)?;
            (SpecTarget::Remote { module }, n, a)
        }
        other => {
            // A non-tuple name-spec is a shape error, not a zero-width
            // tuple; report what was actually seen. The name-spec width
            // label names both accepted shapes, since a remote spec name
            // takes three fields.
            return Err(match other {
                Term::Tuple(e) => ParseError::WrongArity {
                    expected: 2,
                    expected_alt: if is_callback { None } else { Some(3) },
                    got: e.len(),
                    form: name_label,
                },
                _ => ParseError::ExpectedTuple {
                    got: describe(other),
                },
            });
        }
    };

    let ft_terms = expect_list_proper(ft_list_term)?;
    let mut clauses = Vec::with_capacity(ft_terms.len());
    for ft in ft_terms {
        clauses.push(parse_function_type(&ft)?);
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
    let name = expect_atom(elems.next_field())?;
    let arity = expect_u32_arity(&elems.next_field(), "arity")?;
    Ok(FunRef { name, arity })
}
