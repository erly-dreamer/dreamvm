//! Parser entry points.
//!
//! `parse_forms` handles the complete form list; `parse_form` dispatches a
//! single form tuple.  Bodies for typed forms (Record, Type, Spec, Function)
//! return `ParseError::Unimplemented` until the next slice lands; a TODO
//! comment marks each one.  Pretty-printing remains `todo!()`.

use rizer_etf::Term;
use rizer_symbols::Atom;

use crate::decode_helpers::{
    decode_anno, describe, expect_atom, expect_integer_i64, expect_list_proper, expect_string,
    expect_tagged_tuple, expect_tuple_arity, expect_u32_arity, tuple_tag,
};
use crate::error::{ParseError, ParseMarker};
use crate::form::{Form, FunRef, Module};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Parse the bare form-list `Term` produced by the
/// `erl_abstract_code` Dbgi backend (surfaced by
/// `rizer_beam_format::DebugInfo::Erlang.abstract_code`) into a
/// typed [`Module`].
///
/// Takes ownership of the input so the parser can move atoms and
/// `Vec`s out rather than cloning every leaf. Callers that want to
/// keep the original term clone before calling.
///
/// **No `raw_abstract_v1` wrapper at this boundary.** The Dbgi
/// chunk stores `{erl_abstract_code, {AbstrCode, CompilerOpts}}`
/// and `rizer-beam-format` already pulls `AbstrCode` out as a bare
/// form list. The `{raw_abstract_v1, Forms}` shape is a `beam_lib`
/// compatibility wrapper for callers asking for the legacy
/// `abstract_code` chunk name; it never appears at this crate's
/// input boundary.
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
    // Dispatch on the tuple tag.
    let tag = match tuple_tag(&term) {
        Some(t) => t.as_str().to_owned(),
        None => {
            // If it's not a tagged tuple at all, describe what we got.
            return Err(ParseError::ExpectedTuple {
                got: describe(&term),
            });
        }
    };

    match tag.as_str() {
        "attribute" => parse_attribute_form(term),
        "function" => {
            // TODO(item 18b): implement Function form parsing.
            Err(ParseError::Unimplemented { form: "function" })
        }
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
        "file" => parse_file_attribute(anno, value_term),
        "behaviour" | "behavior" => parse_behaviour_attribute(anno, attr_name, value_term),
        "compile" => Ok(Form::Compile {
            options: value_term,
            anno,
        }),
        "record" => {
            // TODO(item 18b): implement Record form parsing.
            Err(ParseError::Unimplemented { form: "record" })
        }
        "type" => Err(ParseError::Unimplemented { form: "type" }),
        "opaque" => Err(ParseError::Unimplemented { form: "opaque" }),
        "spec" => Err(ParseError::Unimplemented { form: "spec" }),
        "callback" => Err(ParseError::Unimplemented { form: "callback" }),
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
// Shared shape: `{Name, Arity}` fun reference
// ---------------------------------------------------------------------------

fn parse_fun_ref(term: Term) -> Result<FunRef, ParseError> {
    let mut elems = expect_tuple_arity(term, 2, "fun_ref")?;
    let name = expect_atom(elems.remove(0))?;
    let arity = expect_u32_arity(elems.remove(0), "arity")?;
    Ok(FunRef { name, arity })
}
