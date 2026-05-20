//! Entry-point decoder: `parse_module` and `probe`.

use rizer_etf::Term;
use rizer_symbols::Atom;

use crate::decode_helpers::{
    describe, expect_atom, expect_list, expect_map, expect_tuple, expect_u32, map_get, map_require,
    meta_file, meta_line,
};
use crate::error::DbgiError;
use crate::types::{
    Attribute, Callback, Clause, Definition, DefinitionKind, ElixirDbgi, Spec, StructDef,
    StructField, TypeDef, TypeVisibility,
};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Decode the Elixir `Dbgi` payload into a typed [`ElixirDbgi`].
///
/// `metadata` is the `Map` component of the `{:elixir_v1, Map, Specs}` tuple
/// surfaced by `rizer_beam_format::DebugInfo::Elixir`. `specs` is the `Specs`
/// component (a list of Erlang absform `{attribute, Line, type|spec|callback,
/// ...}` forms).
///
/// Returns `Err(DbgiError::UnknownVersion { .. })` if the version atom is not
/// `:elixir_v1` (forward-compat guarantee; see behavioural guarantee 2 in the
/// scope doc).
///
/// # Errors
///
/// - [`DbgiError::UnknownVersion`] -- version atom not `:elixir_v1`.
/// - [`DbgiError::UnexpectedShape`] -- a term did not match expected structure.
/// - [`DbgiError::MissingKey`] -- a required metadata map key was absent.
pub fn parse_module(metadata: Term, specs: Term, version: Atom) -> Result<ElixirDbgi, DbgiError> {
    // Behavioural guarantee 2: unknown version -> Err(UnknownVersion).
    if version.as_str() != "elixir_v1" {
        return Err(DbgiError::UnknownVersion {
            version,
            raw: Box::new(metadata),
        });
    }

    let pairs = expect_map(metadata, "metadata")?;

    let module = {
        let t = map_require(&pairs, "module")?;
        expect_atom(t.clone(), "metadata:module")?
    };

    let definitions = {
        let t = map_require(&pairs, "definitions")?;
        decode_definitions(t.clone())?
    };

    let attributes = {
        let t = map_require(&pairs, "attributes")?;
        decode_attributes(t.clone())?
    };

    let struct_def = {
        match map_get(&pairs, "struct") {
            Some(Term::Atom(a)) if a.as_str() == "nil" => None,
            Some(t) => Some(decode_struct_def(t.clone())?),
            None => None,
        }
    };

    let compile_opts = map_require(&pairs, "compile_opts")?.clone();

    let version_atom = {
        // We already validated this is "elixir_v1" above.
        version
    };

    let (decoded_specs, decoded_types, decoded_callbacks) = decode_specs_term(specs)?;

    Ok(ElixirDbgi {
        module,
        version: version_atom,
        definitions,
        attributes,
        struct_def,
        specs: decoded_specs,
        types: decoded_types,
        callbacks: decoded_callbacks,
        compile_opts,
    })
}

/// Returns `true` when `metadata` looks like an Elixir Dbgi metadata map.
///
/// Checks for the presence of a `:definitions` key in what must be a BEAM
/// map term. Cheap O(n) scan; does not fully decode. Per ADR 0018: provides
/// cheap format detection before full decode.
pub fn probe(metadata: &Term) -> bool {
    match metadata {
        Term::Map(pairs) => pairs
            .iter()
            .any(|(k, _)| matches!(k, Term::Atom(a) if a.as_str() == "definitions")),
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// Definitions decoder
// ---------------------------------------------------------------------------

fn decode_definitions(term: Term) -> Result<Vec<Definition>, DbgiError> {
    let entries = expect_list(term, "definitions list")?;
    let mut result = Vec::with_capacity(entries.len());
    for entry in entries {
        result.push(decode_definition(entry)?);
    }
    Ok(result)
}

/// Decode a single definitions entry.
///
/// Shape: `{{Name, Arity}, Kind, Meta, Clauses}`
/// where Meta is a keyword list `[{key, val}, ...]`.
fn decode_definition(term: Term) -> Result<Definition, DbgiError> {
    let elems = expect_tuple(term, 4, "definition 4-tuple")?;
    let mut it = elems.into_iter();

    // {Name, Arity}
    let na_elems = expect_tuple(it.next().unwrap(), 2, "definition {name,arity}")?;
    let mut na_it = na_elems.into_iter();
    let name = expect_atom(na_it.next().unwrap(), "definition name")?;
    let arity = expect_u32(na_it.next().unwrap(), "definition arity")?;

    // Kind
    let kind_atom = expect_atom(it.next().unwrap(), "definition kind")?;
    let kind = decode_definition_kind(&kind_atom)?;

    // Meta: keyword list [{key, val}, ...]
    let meta_terms = expect_list(it.next().unwrap(), "definition meta")?;

    // Clauses: list of {Meta, Args, Guards, Body}
    let clauses_list = expect_list(it.next().unwrap(), "definition clauses")?;

    let line = meta_line(&meta_terms);
    let source_file = meta_file(&meta_terms);

    let clauses = clauses_list
        .into_iter()
        .map(decode_clause)
        .collect::<Result<Vec<_>, _>>()?;

    Ok(Definition {
        name,
        arity,
        kind,
        clauses,
        line,
        source_file,
    })
}

fn decode_definition_kind(atom: &Atom) -> Result<DefinitionKind, DbgiError> {
    match atom.as_str() {
        "def" => Ok(DefinitionKind::Def),
        "defp" => Ok(DefinitionKind::Defp),
        "defmacro" => Ok(DefinitionKind::Defmacro),
        "defmacrop" => Ok(DefinitionKind::Defmacrop),
        _ => Err(DbgiError::UnexpectedShape {
            reason: "definition kind atom",
            payload: crate::error::TermDescription::Atom(atom.as_str().to_owned()),
        }),
    }
}

/// Decode a single clause.
///
/// Shape: `{Meta, Args, Guards, Body}` where Meta is a keyword list.
fn decode_clause(term: Term) -> Result<Clause, DbgiError> {
    let elems = expect_tuple(term, 4, "clause 4-tuple")?;
    let mut it = elems.into_iter();

    let meta_terms = expect_list(it.next().unwrap(), "clause meta")?;
    let args = it.next().unwrap();
    let guards = it.next().unwrap();
    let body = it.next().unwrap();

    let line = meta_line(&meta_terms);

    Ok(Clause {
        args,
        guards,
        body,
        line,
    })
}

// ---------------------------------------------------------------------------
// Attributes decoder
// ---------------------------------------------------------------------------

/// Decode the `:attributes` keyword list.
///
/// Shape: `[{Name, Value}, ...]` where `Value` is what `Module.get_attribute`
/// returns for persisted attributes. Note: the BEAM stores attributes as
/// `[value]` lists but Elixir's Dbgi map already unwraps them.
fn decode_attributes(term: Term) -> Result<Vec<Attribute>, DbgiError> {
    let entries = expect_list(term, "attributes list")?;
    let mut result = Vec::with_capacity(entries.len());
    for entry in entries {
        let pair = expect_tuple(entry, 2, "attribute pair")?;
        let mut it = pair.into_iter();
        let name = expect_atom(it.next().unwrap(), "attribute name")?;
        let value = it.next().unwrap();
        result.push(Attribute { name, value });
    }
    Ok(result)
}

// ---------------------------------------------------------------------------
// Struct decoder
// ---------------------------------------------------------------------------

/// Decode the `:struct` value from the metadata map.
///
/// Since Elixir 1.14+ the value is a list of field-descriptor maps:
/// `[%{field: :name, default: nil, required: true}, ...]`
///
/// Each descriptor map has:
/// - `:field`    -- field name atom
/// - `:default`  -- default value term (`nil` if no default)
/// - `:required` -- `:true` if the field was listed in `@enforce_keys`
///
/// Fields listed as `:required` are also added to `enforce_keys`.
fn decode_struct_def(term: Term) -> Result<StructDef, DbgiError> {
    let entries = expect_list(term, "struct field list")?;
    let mut fields: Vec<StructField> = Vec::new();
    let mut enforce_keys: Vec<Atom> = Vec::new();

    for entry in entries {
        match entry {
            Term::Map(pairs) => {
                let field_name = extract_atom_from_pairs(&pairs, "field", "struct field:field")?;
                let default = extract_term_from_pairs(&pairs, "default").unwrap_or_else(|| {
                    // No default key -- treat as nil.
                    // This path should not occur in well-formed Elixir Dbgi but we
                    // surface nil rather than failing so future versions that omit
                    // the default key don't break the decoder.
                    use std::str::FromStr;
                    Term::Atom(Atom::from_str("nil").unwrap())
                });
                let required = extract_bool_from_pairs(&pairs, "required");

                if required {
                    enforce_keys.push(field_name.clone());
                }
                fields.push(StructField {
                    name: field_name,
                    default,
                });
            }
            other => {
                return Err(DbgiError::UnexpectedShape {
                    reason: "struct field descriptor",
                    payload: describe(&other),
                });
            }
        }
    }

    Ok(StructDef {
        fields,
        enforce_keys,
    })
}

/// Extract an atom-valued key from a map pair list.
fn extract_atom_from_pairs(
    pairs: &[(Term, Term)],
    key: &str,
    context: &'static str,
) -> Result<Atom, DbgiError> {
    for (k, v) in pairs {
        if let Term::Atom(a) = k
            && a.as_str() == key
        {
            return match v {
                Term::Atom(name) => Ok(name.clone()),
                other => Err(DbgiError::UnexpectedShape {
                    reason: context,
                    payload: describe(other),
                }),
            };
        }
    }
    Err(DbgiError::MissingKey { key: "field" })
}

/// Extract an arbitrary-term value from a map pair list.
fn extract_term_from_pairs(pairs: &[(Term, Term)], key: &str) -> Option<Term> {
    pairs.iter().find_map(|(k, v)| {
        if let Term::Atom(a) = k
            && a.as_str() == key
        {
            Some(v.clone())
        } else {
            None
        }
    })
}

/// Extract a boolean atom from a map pair list; returns false if absent or
/// not a boolean atom.
fn extract_bool_from_pairs(pairs: &[(Term, Term)], key: &str) -> bool {
    for (k, v) in pairs {
        if let Term::Atom(a) = k
            && a.as_str() == key
            && let Term::Atom(b) = v
        {
            return b.as_str() == "true";
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Specs term decoder
// ---------------------------------------------------------------------------

/// Decoded output of the specs list: `(specs, types, callbacks)`.
///
/// Factored out as a type alias to keep the `decode_specs_term` signature
/// readable (clippy::type_complexity would fire on an inline triple).
type DecodedSpecs = (Vec<Spec>, Vec<TypeDef>, Vec<Callback>);

/// Decode the `specs` term (a list of Erlang absform attribute forms).
///
/// The `specs` component of `{:elixir_v1, Map, Specs}` is a list of Erlang
/// abstract-format attribute forms that the Elixir compiler generates from
/// `@type`, `@spec`, and `@callback` declarations. Each form has shape:
/// `{attribute, Line, type|opaque|spec|callback|export_type|..., Payload}`.
///
/// We parse these as raw-term holders:
/// - `:spec` -> `Spec` (name/arity from `{{name, arity}, exprs}`)
/// - `:type` -> `TypeDef` with visibility derived from `export_type` forms
/// - `:opaque` -> `TypeDef` with `TypeVisibility::Opaque`
/// - `:callback` -> `Callback`
/// - `:export_type` -> consumed for visibility determination; not a `TypeDef`
///
/// **Type visibility rule:** Elixir compiles both `@type` and `@typep` to
/// `{attribute, Line, :type, ...}` absforms. Distinguishing them requires the
/// `export_type` forms: a `:type` whose `{name, arity}` appears in an
/// `export_type` list is a public `@type`; one that does not appear is a
/// private `@typep`. The decode does a two-pass: collect exported names first,
/// then assign visibility when building TypeDefs.
///
/// Unrecognised attribute kinds are skipped (forward-compat).
fn decode_specs_term(term: Term) -> Result<DecodedSpecs, DbgiError> {
    let forms = expect_list(term, "specs forms list")?;

    // First pass: collect exported type {name, arity} pairs from export_type forms.
    // export_type payload is a keyword list [{name, arity}, ...].
    let mut exported_types: std::collections::HashSet<(String, u32)> =
        std::collections::HashSet::new();
    for form in &forms {
        if let Term::Tuple(elems) = form
            && elems.len() == 4
            && let Term::Atom(tag) = &elems[0]
            && tag.as_str() == "attribute"
            && let Term::Atom(kind) = &elems[2]
            && kind.as_str() == "export_type"
        {
            collect_export_type_names(&elems[3], &mut exported_types);
        }
    }

    // Second pass: decode specs, types, callbacks.
    let mut specs: Vec<Spec> = Vec::new();
    let mut types: Vec<TypeDef> = Vec::new();
    let mut callbacks: Vec<Callback> = Vec::new();

    for form in forms {
        if let Term::Tuple(elems) = &form {
            if elems.len() != 4 {
                continue;
            }
            if !matches!(&elems[0], Term::Atom(a) if a.as_str() == "attribute") {
                continue;
            }
            let line = match &elems[1] {
                Term::SmallInteger(n) => u32::from(*n),
                Term::Integer(n) if *n >= 0 => u32::try_from(*n).unwrap_or(0),
                _ => 0,
            };
            let kind = match &elems[2] {
                Term::Atom(a) => a.as_str().to_owned(),
                _ => continue,
            };
            let payload = elems[3].clone();

            match kind.as_str() {
                "spec" => {
                    if let Some(s) = try_decode_spec(payload, line) {
                        specs.push(s);
                    }
                }
                "type" => {
                    // Distinguish @type vs @typep by consulting the exported set.
                    let visibility = if let Some(vis) =
                        type_visibility_from_payload(&payload, &exported_types)
                    {
                        vis
                    } else {
                        TypeVisibility::Type // fallback; payload was malformed
                    };
                    if let Some(t) = try_decode_typedef(payload, line, visibility) {
                        types.push(t);
                    }
                }
                "opaque" => {
                    if let Some(t) = try_decode_typedef(payload, line, TypeVisibility::Opaque) {
                        types.push(t);
                    }
                }
                "callback" => {
                    if let Some(c) = try_decode_callback(payload, line, false) {
                        callbacks.push(c);
                    }
                }
                // export_type, optional_callbacks, and any future kinds: skip.
                _ => {}
            }
        }
    }

    Ok((specs, types, callbacks))
}

/// Collect `{name, arity}` pairs from an `export_type` payload.
///
/// The payload is a keyword list `[name: arity, ...]` which in ETF is a
/// list of 2-tuples `[{name_atom, arity_int}, ...]`.
fn collect_export_type_names(payload: &Term, out: &mut std::collections::HashSet<(String, u32)>) {
    let items = match payload {
        Term::List { elements, .. } => elements.as_slice(),
        Term::Nil => return,
        _ => return,
    };
    for item in items {
        if let Term::Tuple(kv) = item
            && kv.len() == 2
            && let Term::Atom(name) = &kv[0]
        {
            let arity = match &kv[1] {
                Term::SmallInteger(n) => u32::from(*n),
                Term::Integer(n) if *n >= 0 => u32::try_from(*n).unwrap_or(u32::MAX),
                _ => continue,
            };
            out.insert((name.as_str().to_owned(), arity));
        }
    }
}

/// Determine the visibility of a `:type` attribute from its payload and the
/// exported-type set.
///
/// Returns `Type` if the type name/arity appears in `exported`, `Typep` otherwise.
fn type_visibility_from_payload(
    payload: &Term,
    exported: &std::collections::HashSet<(String, u32)>,
) -> Option<TypeVisibility> {
    if let Term::Tuple(elems) = payload
        && elems.len() == 3
        && let Term::Atom(name) = &elems[0]
    {
        let arity = match &elems[2] {
            Term::Nil => 0u32,
            Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements.len() as u32,
            _ => 0u32,
        };
        let is_exported = exported.contains(&(name.as_str().to_owned(), arity));
        return Some(if is_exported {
            TypeVisibility::Type
        } else {
            TypeVisibility::Typep
        });
    }
    None
}

/// Attempt to decode a `{attribute, Line, spec, {{Name, Arity}, Exprs}}` payload.
///
/// The `spec` payload is `{{Name, Arity}, Exprs}`.
fn try_decode_spec(payload: Term, line: u32) -> Option<Spec> {
    // Payload: {{name, arity}, [spec_expr, ...]}
    if let Term::Tuple(elems) = payload
        && elems.len() == 2
        && let Term::Tuple(na) = &elems[0]
        && na.len() == 2
        && let Term::Atom(name) = &na[0]
    {
        let arity = match &na[1] {
            Term::SmallInteger(n) => u32::from(*n),
            Term::Integer(n) if *n >= 0 => u32::try_from(*n).ok()?,
            _ => return None,
        };
        return Some(Spec {
            name: name.clone(),
            arity,
            spec: elems[1].clone(),
            line,
        });
    }
    None
}

/// Attempt to decode a type attribute payload.
///
/// The `type` / `typep` / `opaque` payload is `{name, type_expr, [type_vars]}`.
fn try_decode_typedef(payload: Term, line: u32, visibility: TypeVisibility) -> Option<TypeDef> {
    if let Term::Tuple(elems) = payload
        && elems.len() == 3
        && let Term::Atom(name) = &elems[0]
    {
        // Arity is the number of type variables (element 2 is the list).
        let arity = match &elems[2] {
            Term::Nil => 0,
            Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements.len() as u32,
            _ => 0,
        };
        return Some(TypeDef {
            name: name.clone(),
            arity,
            visibility,
            definition: elems[1].clone(),
            line,
        });
    }
    None
}

/// Attempt to decode a callback attribute payload.
///
/// The `callback` payload is `{{Name, Arity}, Exprs}`.
fn try_decode_callback(payload: Term, line: u32, optional: bool) -> Option<Callback> {
    // Same shape as spec payload.
    if let Term::Tuple(elems) = payload
        && elems.len() == 2
        && let Term::Tuple(na) = &elems[0]
        && na.len() == 2
        && let Term::Atom(name) = &na[0]
    {
        let arity = match &na[1] {
            Term::SmallInteger(n) => u32::from(*n),
            Term::Integer(n) if *n >= 0 => u32::try_from(*n).ok()?,
            _ => return None,
        };
        return Some(Callback {
            name: name.clone(),
            arity,
            spec: elems[1].clone(),
            optional,
            line,
        });
    }
    None
}
