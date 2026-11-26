//! Entry-point decoder: `parse_module` and `probe`.

use erly_etf::Term;
use erly_symbols::Atom;

use crate::elixir_dbgi::decode_helpers::{
    describe, expect_atom, expect_list, expect_map, expect_tuple, expect_u32, map_take,
    map_take_required, meta_file, meta_line, utf8_string,
};
use crate::elixir_dbgi::error::{DbgiError, TermDescription};
use crate::elixir_dbgi::types::{
    AfterVerifyEntry, Attribute, Callback, Clause, Definition, DefinitionKind, DeprecatedEntry,
    ElixirDbgi, FunArity, Spec, StructDef, StructField, TypeDef, TypeVisibility,
};

// ---------------------------------------------------------------------------
// Public entry points
// ---------------------------------------------------------------------------

/// Decode the Elixir `Dbgi` payload into a typed [`ElixirDbgi`].
///
/// `metadata` is the `Map` component of the `{:elixir_v1, Map, Specs}` tuple
/// surfaced by `erly_beam::DebugInfo::Elixir`. `specs` is the `Specs`
/// component (a list of Erlang absform `{attribute, Line, type|spec|callback,
/// ...}` forms).
///
/// Returns [`DbgiError::UnknownVersion`] if the version atom is not
/// `:elixir_v1`; the raw metadata is preserved on that error so
/// forward-compatible tooling can inspect it.
///
/// # Errors
///
/// - [`DbgiError::UnknownVersion`] -- version atom not `:elixir_v1`.
/// - [`DbgiError::UnexpectedShape`] -- a term did not match expected structure.
/// - [`DbgiError::MissingKey`] -- a required metadata map key was absent.
/// - [`DbgiError::InvalidUtf8`] -- a binary path or deprecation reason was
///   not valid UTF-8.
pub fn parse_module(metadata: Term, specs: Term, version: Atom) -> Result<ElixirDbgi, DbgiError> {
    // Behavioural guarantee 2: unknown version -> Err(UnknownVersion).
    if version.as_str() != "elixir_v1" {
        return Err(DbgiError::UnknownVersion {
            version,
            raw: Box::new(metadata),
        });
    }

    let mut pairs = expect_map(metadata, "metadata")?;

    let module = expect_atom(map_take_required(&mut pairs, "module")?, "metadata:module")?;

    let definitions = decode_definitions(map_take_required(&mut pairs, "definitions")?)?;

    let attributes = decode_attributes(map_take_required(&mut pairs, "attributes")?)?;

    let struct_def = {
        match map_take(&mut pairs, "struct") {
            Some(Term::Atom(ref a)) if a.as_str() == "nil" => None,
            Some(t) => Some(decode_struct_def(t)?),
            None => None,
        }
    };

    let compile_opts = map_take_required(&mut pairs, "compile_opts")?;

    // Additional ModuleMap keys (elixir_module.erl:212-222).

    let anno = map_take(&mut pairs, "anno").unwrap_or(Term::Nil);

    let file = match map_take(&mut pairs, "file") {
        Some(t) => decode_binary_or_charlist_path(&t, "metadata:file")?,
        None => None,
    };

    let relative_file = match map_take(&mut pairs, "relative_file") {
        Some(t) => decode_binary_or_charlist_path(&t, "metadata:relative_file")?,
        None => None,
    };

    let deprecated = {
        match map_take(&mut pairs, "deprecated") {
            Some(t) => decode_deprecated_list(t)?,
            None => Vec::new(),
        }
    };

    let defines_behaviour = {
        match map_take(&mut pairs, "defines_behaviour") {
            None => false,
            Some(Term::Atom(ref a)) if a.as_str() == "true" => true,
            Some(Term::Atom(ref a)) if a.as_str() == "false" => false,
            Some(other) => {
                return Err(DbgiError::UnexpectedShape {
                    reason: "metadata:defines_behaviour: expected atom true or false",
                    payload: describe(&other),
                });
            }
        }
    };

    let impls = {
        match map_take(&mut pairs, "impls") {
            Some(t) => decode_term_list(t)?,
            None => Vec::new(),
        }
    };

    let after_verify = {
        match map_take(&mut pairs, "after_verify") {
            Some(t) => decode_after_verify_list(t)?,
            None => Vec::new(),
        }
    };

    let unreachable = {
        match map_take(&mut pairs, "unreachable") {
            Some(t) => decode_fun_arity_list(t)?,
            None => Vec::new(),
        }
    };

    let (decoded_specs, decoded_types, mut decoded_callbacks, optional_set) =
        decode_specs_term(specs)?;

    // Fix 4: cross-reference optional_callbacks into Callback.is_optional.
    for cb in &mut decoded_callbacks {
        let key = (cb.name.clone(), cb.arity);
        if optional_set.contains(&key) {
            cb.is_optional = true;
        }
    }

    Ok(ElixirDbgi {
        module,
        version,
        definitions,
        attributes,
        struct_def,
        specs: decoded_specs,
        types: decoded_types,
        callbacks: decoded_callbacks,
        compile_opts,
        anno,
        file,
        relative_file,
        deprecated,
        defines_behaviour,
        impls,
        after_verify,
        unreachable,
    })
}

/// Returns `true` when `metadata` looks like an Elixir Dbgi metadata map.
///
/// Checks for the presence of a `:definitions` key in a BEAM map term. Cheap
/// scan that does not fully decode; useful when routing bytes between several
/// BEAM format readers.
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

    let line = meta_line(&meta_terms)?;
    let source_file = meta_file(&meta_terms)?;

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
            payload: TermDescription::Atom(atom.as_str().to_owned()),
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

    let line = meta_line(&meta_terms)?;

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
        let (field_name, default, required) = decode_struct_field(entry)?;
        if required {
            enforce_keys.push(field_name.clone());
        }
        fields.push(StructField {
            name: field_name,
            default,
        });
    }

    Ok(StructDef {
        fields,
        enforce_keys,
    })
}

/// Decode one struct field descriptor with a single map-pair traversal.
///
/// `required` defaults to false when absent. Present non-boolean values remain
/// typed errors rather than being silently treated as non-required.
fn decode_struct_field(entry: Term) -> Result<(Atom, Term, bool), DbgiError> {
    let pairs = expect_map(entry, "struct field descriptor")?;
    let mut field_name = None;
    let mut default = None;
    let mut required = None;

    for (key, value) in pairs {
        let Term::Atom(key) = &key else {
            continue;
        };
        match key.as_str() {
            "field" if field_name.is_none() => match &value {
                Term::Atom(name) => field_name = Some(name.clone()),
                other => {
                    return Err(DbgiError::UnexpectedShape {
                        reason: "struct field:field",
                        payload: describe(other),
                    });
                }
            },
            "default" if default.is_none() => default = Some(value),
            "required" if required.is_none() => {
                required = Some(match &value {
                    Term::Atom(value) if value.as_str() == "true" => true,
                    Term::Atom(value) if value.as_str() == "false" => false,
                    other => {
                        return Err(DbgiError::UnexpectedShape {
                            reason: "boolean field: expected atom true or false",
                            payload: describe(other),
                        });
                    }
                });
            }
            _ => {}
        }
    }

    Ok((
        field_name.ok_or(DbgiError::MissingKey { key: "field" })?,
        default.ok_or(DbgiError::MissingKey { key: "default" })?,
        required.unwrap_or(false),
    ))
}

// ---------------------------------------------------------------------------
// Specs term decoder
// ---------------------------------------------------------------------------

/// Decoded output of the specs list: `(specs, types, callbacks, optional_callbacks_set)`.
///
/// The `optional_callbacks_set` carries the `{name, arity}` pairs gathered
/// from any `optional_callbacks` attribute forms in the specs list. The caller
/// uses this set to mark matching `Callback` entries as `is_optional = true`.
///
/// Factored out as a type alias to keep the `decode_specs_term` signature
/// readable (clippy::type_complexity would fire on an inline 4-tuple).
type DecodedSpecs = (
    Vec<Spec>,
    Vec<TypeDef>,
    Vec<Callback>,
    std::collections::HashSet<(Atom, u32)>,
);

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
/// - `:callback` -> `Callback` (with `is_optional = false`; the caller applies
///   the optional-callbacks cross-reference using the returned set)
/// - `:export_type` -> consumed for visibility determination; not a `TypeDef`
/// - `:optional_callbacks` -> collected into the returned `HashSet`; the
///   caller uses this to set `Callback.is_optional = true` by cross-reference.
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

    // First pass: collect exported type {name, arity} pairs from export_type
    // forms, and optional_callbacks {name, arity} pairs.
    let mut exported_types: std::collections::HashSet<(Atom, u32)> =
        std::collections::HashSet::new();
    let mut optional_callbacks: std::collections::HashSet<(Atom, u32)> =
        std::collections::HashSet::new();
    for form in &forms {
        if let Term::Tuple(elems) = form
            && elems.len() == 4
            && let Term::Atom(tag) = &elems[0]
            && tag.as_str() == "attribute"
            && let Term::Atom(kind) = &elems[2]
        {
            match kind.as_str() {
                "export_type" => {
                    collect_export_type_names(
                        &elems[3],
                        "export_type payload",
                        &mut exported_types,
                    )?;
                }
                "optional_callbacks" => {
                    // {attribute, Line, optional_callbacks, [{Name, Arity}, ...]}
                    // Same list-of-{name,arity} shape as export_type.
                    collect_export_type_names(
                        &elems[3],
                        "optional_callbacks payload",
                        &mut optional_callbacks,
                    )?;
                }
                _ => {}
            }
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
            let kind = match &elems[2] {
                Term::Atom(a) => a.as_str(),
                // A non-atom kind is not a shape this decoder consumes;
                // the unknown-kind skip policy applies before any
                // payload or annotation interpretation.
                _ => continue,
            };
            // Skip the forms this pass does not decode *before*
            // interpreting the annotation: unknown kinds are
            // forward-compat skips, and export_type /
            // optional_callbacks payloads were already consumed (and
            // validated) in pass one. OTP's general annotation model
            // admits non-integer annotations (`erl_anno.erl:181-208`),
            // so validating the location of a skipped record would
            // reject metadata the declared policy accepts.
            match kind {
                "spec" | "type" | "opaque" | "callback" => {}
                _ => continue,
            }
            let line = match &elems[1] {
                Term::SmallInteger(n) => u32::from(*n),
                Term::Integer(n) if *n >= 0 => {
                    u32::try_from(*n).map_err(|_| DbgiError::UnexpectedShape {
                        reason: "absform attribute line overflow",
                        payload: TermDescription::Integer((*n).into()),
                    })?
                }
                other => {
                    return Err(DbgiError::UnexpectedShape {
                        reason: "absform attribute line not an integer",
                        payload: describe(other),
                    });
                }
            };
            let payload = elems[3].clone();

            match kind {
                "spec" => {
                    specs.push(decode_spec(payload, line)?);
                }
                "type" => {
                    // Distinguish @type vs @typep by consulting the exported set.
                    // Visibility is determined inside decode_typedef so no
                    // fabricated fallback is needed here.
                    types.push(decode_typedef(payload, line, &exported_types)?);
                }
                "opaque" => {
                    types.push(decode_typedef_opaque(payload, line)?);
                }
                // @macrocallback is emitted as a :callback absform named
                // MACRO-<f> with arity+1; there is no :macrocallback debug-info
                // kind (see is_macro detection).
                "callback" => {
                    callbacks.push(decode_callback(payload, line)?);
                }
                // export_type, optional_callbacks, and every unknown
                // kind were already skipped before annotation
                // interpretation.
                _ => unreachable!("kind pre-filter admits only decoded kinds"),
            }
        }
    }

    Ok((specs, types, callbacks, optional_callbacks))
}

/// Collect `{name, arity}` pairs from an `export_type` (or
/// `optional_callbacks`) payload.
///
/// The payload is a keyword list `[name: arity, ...]` which in ETF is a
/// proper list of 2-tuples `[{name_atom, arity_int}, ...]`.
///
/// A malformed entry surfaces as a typed error rather than being dropped:
/// dropping would mis-classify a public `@type` as private `@typep`, or
/// leave an optional callback marked required.
fn collect_export_type_names(
    payload: &Term,
    context: &'static str,
    out: &mut std::collections::HashSet<(Atom, u32)>,
) -> Result<(), DbgiError> {
    let (elements, tail) = match payload {
        Term::List { elements, tail } => (elements.as_slice(), tail.as_ref()),
        Term::Nil => return Ok(()),
        other => {
            return Err(DbgiError::UnexpectedShape {
                reason: context,
                payload: describe(other),
            });
        }
    };
    if !matches!(tail, Term::Nil) {
        return Err(DbgiError::UnexpectedShape {
            reason: context,
            payload: describe(tail),
        });
    }
    for item in elements {
        let Term::Tuple(kv) = item else {
            return Err(DbgiError::UnexpectedShape {
                reason: context,
                payload: describe(item),
            });
        };
        if kv.len() != 2 {
            return Err(DbgiError::UnexpectedShape {
                reason: context,
                payload: describe(item),
            });
        }
        let Term::Atom(name) = &kv[0] else {
            return Err(DbgiError::UnexpectedShape {
                reason: context,
                payload: describe(&kv[0]),
            });
        };
        let arity = match &kv[1] {
            Term::SmallInteger(n) => u32::from(*n),
            Term::Integer(n) if *n >= 0 => {
                u32::try_from(*n).map_err(|_| DbgiError::UnexpectedShape {
                    reason: context,
                    payload: TermDescription::Integer((*n).into()),
                })?
            }
            other => {
                return Err(DbgiError::UnexpectedShape {
                    reason: context,
                    payload: describe(other),
                });
            }
        };
        out.insert((name.clone(), arity));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// ModuleMap supplementary decoders
// ---------------------------------------------------------------------------

/// Decode a binary or charlist path term into a UTF-8 `String`.
///
/// The Elixir compiler's `:file` and `:relative_file` keys can be either a
/// binary (`Term::Binary`) or an Erlang charlist (`Term::List` of integers),
/// depending on the BEAM toolchain version and bootstrap mode.
///
/// - `Term::Nil` -> `Ok(None)` (legitimately empty path).
/// - `Term::Binary` with invalid UTF-8 -> `Err(InvalidUtf8)`.
/// - charlist with a non-integer element or invalid codepoint ->
///   `Err(UnexpectedShape)`. A malformed codepoint surfaces as a typed
///   error rather than a fabricated partial path.
/// - non-binary, non-list term -> `Err(UnexpectedShape)`.
fn decode_binary_or_charlist_path(
    term: &Term,
    context: &'static str,
) -> Result<Option<String>, DbgiError> {
    match term {
        Term::Binary(bytes) => utf8_string(bytes, context).map(Some),
        Term::Nil => Ok(None), // empty list = no path
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => {
            // Charlist: list of codepoint integers.
            let mut chars = String::with_capacity(elements.len());
            for e in elements {
                let cp = match e {
                    Term::SmallInteger(n) => u32::from(*n),
                    Term::Integer(n) if *n >= 0 => {
                        u32::try_from(*n).map_err(|_| DbgiError::UnexpectedShape {
                            reason: "charlist path: codepoint integer overflow",
                            payload: TermDescription::Integer((*n).into()),
                        })?
                    }
                    other => {
                        return Err(DbgiError::UnexpectedShape {
                            reason: "charlist path: element not a non-negative integer",
                            payload: describe(other),
                        });
                    }
                };
                let ch = char::from_u32(cp).ok_or(DbgiError::UnexpectedShape {
                    reason: "charlist path: invalid Unicode codepoint",
                    payload: TermDescription::Integer(cp.into()),
                })?;
                chars.push(ch);
            }
            Ok(Some(chars))
        }
        other => Err(DbgiError::UnexpectedShape {
            reason: context,
            payload: describe(other),
        }),
    }
}

/// Decode the `deprecated` list from the module map.
///
/// Wire shape: list of `{{name_atom, arity_int}, reason_binary}` tuples.
fn decode_deprecated_list(term: Term) -> Result<Vec<DeprecatedEntry>, DbgiError> {
    let items = expect_list(term, "deprecated list")?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match &item {
            Term::Tuple(elems) if elems.len() == 2 => {
                // First element: {name, arity}
                let na_desc = describe(&elems[0]);
                let (name, arity) = match &elems[0] {
                    Term::Tuple(na) if na.len() == 2 => {
                        let name = match &na[0] {
                            Term::Atom(a) => a.clone(),
                            other => {
                                return Err(DbgiError::UnexpectedShape {
                                    reason: "deprecated entry: name not an atom",
                                    payload: describe(other),
                                });
                            }
                        };
                        let arity = match &na[1] {
                            Term::SmallInteger(n) => u32::from(*n),
                            Term::Integer(n) if *n >= 0 => {
                                u32::try_from(*n).map_err(|_| DbgiError::UnexpectedShape {
                                    reason: "deprecated entry: arity overflow",
                                    payload: TermDescription::Integer((*n).into()),
                                })?
                            }
                            other => {
                                return Err(DbgiError::UnexpectedShape {
                                    reason: "deprecated entry: arity not a non-negative integer",
                                    payload: describe(other),
                                });
                            }
                        };
                        (name, arity)
                    }
                    _ => {
                        return Err(DbgiError::UnexpectedShape {
                            reason: "deprecated entry: first element not a {name,arity} tuple",
                            payload: na_desc,
                        });
                    }
                };
                // Second element: reason binary
                let reason = match &elems[1] {
                    Term::Binary(bytes) => utf8_string(bytes, "deprecated entry: reason")?,
                    other => {
                        return Err(DbgiError::UnexpectedShape {
                            reason: "deprecated entry: reason not a binary",
                            payload: describe(other),
                        });
                    }
                };
                out.push(DeprecatedEntry {
                    name,
                    arity,
                    reason,
                });
            }
            other => {
                return Err(DbgiError::UnexpectedShape {
                    reason: "deprecated list element not a 2-tuple",
                    payload: describe(other),
                });
            }
        }
    }
    Ok(out)
}

/// Decode the `after_verify` list from the module map.
///
/// Wire shape: list of `{module_atom, fun_atom}` 2-tuples.
fn decode_after_verify_list(term: Term) -> Result<Vec<AfterVerifyEntry>, DbgiError> {
    let items = expect_list(term, "after_verify list")?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match &item {
            Term::Tuple(elems) if elems.len() == 2 => {
                let module = match &elems[0] {
                    Term::Atom(a) => a.clone(),
                    other => {
                        return Err(DbgiError::UnexpectedShape {
                            reason: "after_verify entry: module not an atom",
                            payload: describe(other),
                        });
                    }
                };
                let function = match &elems[1] {
                    Term::Atom(a) => a.clone(),
                    other => {
                        return Err(DbgiError::UnexpectedShape {
                            reason: "after_verify entry: function not an atom",
                            payload: describe(other),
                        });
                    }
                };
                out.push(AfterVerifyEntry { module, function });
            }
            other => {
                return Err(DbgiError::UnexpectedShape {
                    reason: "after_verify list element not a 2-tuple",
                    payload: describe(other),
                });
            }
        }
    }
    Ok(out)
}

/// Decode the `unreachable` list from the module map.
///
/// Wire shape: list of `{name_atom, arity_int}` 2-tuples.
fn decode_fun_arity_list(term: Term) -> Result<Vec<FunArity>, DbgiError> {
    let items = expect_list(term, "unreachable list")?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        match &item {
            Term::Tuple(elems) if elems.len() == 2 => {
                let name = match &elems[0] {
                    Term::Atom(a) => a.clone(),
                    other => {
                        return Err(DbgiError::UnexpectedShape {
                            reason: "unreachable entry: name not an atom",
                            payload: describe(other),
                        });
                    }
                };
                let arity = match &elems[1] {
                    Term::SmallInteger(n) => u32::from(*n),
                    Term::Integer(n) if *n >= 0 => {
                        u32::try_from(*n).map_err(|_| DbgiError::UnexpectedShape {
                            reason: "unreachable entry: arity overflow",
                            payload: TermDescription::Integer((*n).into()),
                        })?
                    }
                    other => {
                        return Err(DbgiError::UnexpectedShape {
                            reason: "unreachable entry: arity not a non-negative integer",
                            payload: describe(other),
                        });
                    }
                };
                out.push(FunArity { name, arity });
            }
            other => {
                return Err(DbgiError::UnexpectedShape {
                    reason: "unreachable list element not a 2-tuple",
                    payload: describe(other),
                });
            }
        }
    }
    Ok(out)
}

/// Decode a raw term list from a module-map value.
///
/// Used for the `impls` key whose entries are complex 7-tuples whose internal
/// shape is implementation-coupled (`{{name, arity}, context, defaults, kind,
/// line, file, value}`; see `Module.compile_impl/7` in `module.ex`). The list
/// items are surfaced as raw `Term` values; callers walk them directly.
fn decode_term_list(term: Term) -> Result<Vec<Term>, DbgiError> {
    expect_list(term, "term list")
}

/// Decode a `{attribute, Line, spec, {{Name, Arity}, Exprs}}` payload.
///
/// The `spec` payload is `{{Name, Arity}, Exprs}`. Returns
/// `Err(DbgiError::UnexpectedShape)` when the payload is malformed.
fn decode_spec(payload: Term, line: u32) -> Result<Spec, DbgiError> {
    // Payload: {{name, arity}, [spec_expr, ...]}
    match &payload {
        Term::Tuple(elems) if elems.len() == 2 => {
            let na_desc = describe(&elems[0]);
            match &elems[0] {
                Term::Tuple(na) if na.len() == 2 => {
                    let name = match &na[0] {
                        Term::Atom(a) => a.clone(),
                        other => {
                            return Err(DbgiError::UnexpectedShape {
                                reason: "spec name not an atom",
                                payload: describe(other),
                            });
                        }
                    };
                    let arity = match &na[1] {
                        Term::SmallInteger(n) => u32::from(*n),
                        Term::Integer(n) if *n >= 0 => {
                            u32::try_from(*n).map_err(|_| DbgiError::UnexpectedShape {
                                reason: "spec arity overflow",
                                payload: TermDescription::Integer((*n).into()),
                            })?
                        }
                        other => {
                            return Err(DbgiError::UnexpectedShape {
                                reason: "spec arity not a non-negative integer",
                                payload: describe(other),
                            });
                        }
                    };
                    Ok(Spec {
                        name,
                        arity,
                        spec: elems[1].clone(),
                        line,
                    })
                }
                _ => Err(DbgiError::UnexpectedShape {
                    reason: "spec payload: first element not a {name,arity} 2-tuple",
                    payload: na_desc,
                }),
            }
        }
        other => Err(DbgiError::UnexpectedShape {
            reason: "spec payload not a 2-tuple",
            payload: describe(other),
        }),
    }
}

/// Extract the declaration-order type-variable names from the third element
/// of a `{Name, Body, [Vars]}` type payload.
///
/// Each entry is a `{var, ANNO, Name}` term; the names are preserved verbatim
/// in declaration order, including phantom params (`_ignored`) and the LHS of
/// an `ann_type` annotation. Both Erlang (`erl_parse.yrl` `build_typed_attribute`,
/// producing `{TypeName, Type, Args}`) and Elixir (`kernel/typespec.ex`,
/// producing `type = {name, spec, vars}`) emit this shape.
///
/// `reason` distinguishes the `type` and `opaque` error contexts.
fn decode_type_vars(term: &Term, reason: &'static str) -> Result<Vec<Atom>, DbgiError> {
    let elements = match term {
        Term::Nil => return Ok(Vec::new()),
        Term::List { elements, tail } if matches!(**tail, Term::Nil) => elements,
        other => {
            return Err(DbgiError::UnexpectedShape {
                reason,
                payload: describe(other),
            });
        }
    };
    let mut vars = Vec::with_capacity(elements.len());
    for entry in elements {
        match entry {
            Term::Tuple(parts)
                if parts.len() == 3
                    && matches!(&parts[0], Term::Atom(a) if a.as_str() == "var") =>
            {
                match &parts[2] {
                    Term::Atom(name) => vars.push(name.clone()),
                    other => {
                        return Err(DbgiError::UnexpectedShape {
                            reason: "type var name not an atom",
                            payload: describe(other),
                        });
                    }
                }
            }
            other => {
                return Err(DbgiError::UnexpectedShape {
                    reason: "type var not a {var, _, Name} term",
                    payload: describe(other),
                });
            }
        }
    }
    Ok(vars)
}

/// Decode a `:type` attribute payload, determining visibility from the
/// exported-type set.
///
/// The `type` payload is `{name, type_expr, [type_vars]}`. Returns
/// `Err(DbgiError::UnexpectedShape)` when the payload is malformed.
fn decode_typedef(
    payload: Term,
    line: u32,
    exported: &std::collections::HashSet<(Atom, u32)>,
) -> Result<TypeDef, DbgiError> {
    match &payload {
        Term::Tuple(elems) if elems.len() == 3 => {
            let name = match &elems[0] {
                Term::Atom(a) => a.clone(),
                other => {
                    return Err(DbgiError::UnexpectedShape {
                        reason: "type name not an atom",
                        payload: describe(other),
                    });
                }
            };
            // Element 2 is the declaration-order var list; preserve the names.
            let vars = decode_type_vars(&elems[2], "type vars")?;
            let arity = vars.len() as u32;
            let is_exported = exported.contains(&(name.clone(), arity));
            let visibility = if is_exported {
                TypeVisibility::Type
            } else {
                TypeVisibility::Typep
            };
            Ok(TypeDef {
                name,
                arity,
                vars,
                visibility,
                definition: elems[1].clone(),
                line,
            })
        }
        other => Err(DbgiError::UnexpectedShape {
            reason: "type payload not a 3-tuple",
            payload: describe(other),
        }),
    }
}

/// Decode an `:opaque` attribute payload.
///
/// The `opaque` payload is `{name, type_expr, [type_vars]}`. Visibility is
/// always `TypeVisibility::Opaque`. Returns `Err(DbgiError::UnexpectedShape)`
/// when the payload is malformed.
fn decode_typedef_opaque(payload: Term, line: u32) -> Result<TypeDef, DbgiError> {
    match &payload {
        Term::Tuple(elems) if elems.len() == 3 => {
            let name = match &elems[0] {
                Term::Atom(a) => a.clone(),
                other => {
                    return Err(DbgiError::UnexpectedShape {
                        reason: "opaque type name not an atom",
                        payload: describe(other),
                    });
                }
            };
            let vars = decode_type_vars(&elems[2], "opaque type vars")?;
            let arity = vars.len() as u32;
            Ok(TypeDef {
                name,
                arity,
                vars,
                visibility: TypeVisibility::Opaque,
                definition: elems[1].clone(),
                line,
            })
        }
        other => Err(DbgiError::UnexpectedShape {
            reason: "opaque payload not a 3-tuple",
            payload: describe(other),
        }),
    }
}

/// Decode a callback attribute payload.
///
/// The `callback` payload is `{{Name, Arity}, Exprs}`. `is_macro` is derived
/// from the name: Elixir compiles `@macrocallback` to a `:callback` absform
/// whose name carries the `MACRO-` macro-mangling prefix (and arity+1 for the
/// implicit `__CALLER__` argument). `MACRO-` is not valid Elixir identifier
/// syntax, so only the compiler's macrocallback mangling produces it. The name
/// and arity are surfaced verbatim; the caller strips the prefix and
/// subtracts 1 for the logical form. Returns `Err(DbgiError::UnexpectedShape)`
/// when the payload is malformed.
fn decode_callback(payload: Term, line: u32) -> Result<Callback, DbgiError> {
    // Same shape as spec payload.
    match &payload {
        Term::Tuple(elems) if elems.len() == 2 => {
            let na_desc = describe(&elems[0]);
            match &elems[0] {
                Term::Tuple(na) if na.len() == 2 => {
                    let name = match &na[0] {
                        Term::Atom(a) => a.clone(),
                        other => {
                            return Err(DbgiError::UnexpectedShape {
                                reason: "callback name not an atom",
                                payload: describe(other),
                            });
                        }
                    };
                    let arity = match &na[1] {
                        Term::SmallInteger(n) => u32::from(*n),
                        Term::Integer(n) if *n >= 0 => {
                            u32::try_from(*n).map_err(|_| DbgiError::UnexpectedShape {
                                reason: "callback arity overflow",
                                payload: TermDescription::Integer((*n).into()),
                            })?
                        }
                        other => {
                            return Err(DbgiError::UnexpectedShape {
                                reason: "callback arity not a non-negative integer",
                                payload: describe(other),
                            });
                        }
                    };
                    let is_macro = name.as_str().starts_with("MACRO-");
                    Ok(Callback {
                        name,
                        arity,
                        spec: elems[1].clone(),
                        is_macro,
                        // is_optional is set false here; the caller in
                        // parse_module applies the optional_callbacks cross-ref.
                        is_optional: false,
                        line,
                    })
                }
                _ => Err(DbgiError::UnexpectedShape {
                    reason: "callback payload: first element not a {name,arity} 2-tuple",
                    payload: na_desc,
                }),
            }
        }
        other => Err(DbgiError::UnexpectedShape {
            reason: "callback payload not a 2-tuple",
            payload: describe(other),
        }),
    }
}
