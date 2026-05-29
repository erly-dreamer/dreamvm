//! `parse` entry point: decode a Gleam `.cache` file into a `ModuleInterface`.
//!
//! The public entry point is [`parse`]. Internally the work is split into
//! per-struct helpers that walk Cap'n Proto readers into owned Rust types.
//!
//! The schema-version check runs first (Cap'n Proto messages are random-
//! access; the version field is readable before the rest is decoded).
//! If the cache's `requiredVersion` exceeds the schema floor baked into
//! this crate, we surface `GleamCacheError::UnsupportedVersion` rather
//! than letting the field-walk fail in a confusing way.
//!
//! Recursion depth for types and constants is bounded by Cap'n Proto's
//! `ReaderOptions::nesting_limit` (default 64). Any nested struct that
//! exceeds that is rejected by the `capnp` crate with a framing error,
//! surfacing to us as `GleamCacheError::Framing`.

use std::collections::BTreeMap;

use crate::cache_schema::schema_capnp::{
    self as schema, accessors_map, bit_array_segment, bit_array_segment_option, constant, external,
    field_map, implementations, inferred_variant, line_numbers, module, option,
    positional_accessors, publicity, purity, record_accessor, reference, reference_kind,
    reference_map, references, src_span, type_, type_alias_constructor, type_constructor,
    type_value_constructor, type_value_constructor_parameter, types_variant_constructors,
    value_constructor, value_constructor_variant, variant_specific_accessors, version,
};
use crate::error::GleamCacheError;
use crate::types::{
    AccessorsMap, BitArraySegment, BitArraySegmentOption, Character, Constant, External, FieldMap,
    Implementations, InferredVariant, LineNumbers, ModuleInterface, Publicity, Purity,
    RecordAccessor, Reference, ReferenceKind, ReferenceMap, References, SrcSpan, Type,
    TypeAliasConstructor, TypeConstructor, TypeValueConstructor, TypeValueConstructorParameter,
    TypesVariantConstructors, ValueConstructor, ValueVariant, Version,
};

/// Maximum `requiredVersion` this crate accepts from a cache file.
///
/// Gleam writes a `requiredVersion` field into each `.cache` file equal to
/// the minimum Gleam compiler version that can decode the cache. This crate
/// was designed and tested against the Gleam 1.15.0 release (the
/// `mise.toml`-pinned version). Caches compiled by Gleam versions up to and
/// including 1.15.0 are accepted; caches that demand a higher version are
/// rejected with `GleamCacheError::UnsupportedVersion`.
///
/// The rationale: Cap'n Proto's wire format is forward-compatible at the
/// field level (new fields are zero-initialized for old readers). However,
/// if a cache's `requiredVersion` exceeds this constant, the Gleam compiler
/// may have added new schema features we haven't modelled yet. We surface the
/// mismatch explicitly rather than silently returning incomplete data.
///
/// When `mise.toml` bumps the pinned Gleam version, this constant must be
/// updated to match and the fixture corpus regenerated.
pub const SCHEMA_FLOOR: Version = Version {
    major: 1,
    minor: 15,
    patch: 0,
};

/// Decode a Gleam `.cache` file from raw bytes into a `ModuleInterface`.
///
/// The input must be the raw bytes of a `.cache` file as written by the
/// Gleam compiler. The function decodes the packed Cap'n Proto framing,
/// validates the schema version, and walks the message into owned native
/// Rust types. Never panics on user input; all errors surface as
/// `GleamCacheError`.
///
/// # Errors
///
/// - `GleamCacheError::Framing` -- truncated input, invalid Cap'n Proto
///   header, or malformed packed-encoding stream.
/// - `GleamCacheError::UnsupportedVersion` -- the cache's `requiredVersion`
///   exceeds the schema floor this crate vendors.
/// - `GleamCacheError::InvalidUtf8` -- a `Text` field in the schema decoded
///   as non-UTF-8 bytes (indicates a corrupted cache).
/// - `GleamCacheError::InvalidUnion` -- a union variant is unset or has an
///   out-of-range discriminant tag.
pub fn parse(bytes: &[u8]) -> Result<ModuleInterface, GleamCacheError> {
    let message =
        capnp::serialize_packed::read_message(&mut &*bytes, capnp::message::ReaderOptions::new())?;
    let root: module::Reader<'_> = message.get_root()?;

    // Version check: bail before the heavier decode if the cache demands a
    // Gleam newer than the schema we vendor knows about.
    let cache_required = decode_version(&root.get_required_version()?);
    if cache_required > SCHEMA_FLOOR {
        return Err(GleamCacheError::UnsupportedVersion {
            cache_required,
            crate_schema: SCHEMA_FLOOR,
        });
    }

    let name = text_field(root.get_name()?, "module.name")?;
    let package = text_field(root.get_package()?, "module.package")?;
    let src_path = text_field(root.get_src_path()?, "module.srcPath")?;
    let is_internal = root.get_is_internal();
    let contains_echo = root.get_contains_echo();
    let line_numbers = decode_line_numbers(&root.get_line_numbers()?)?;
    let documentation = decode_text_list(root.get_documentation()?, "module.documentation")?;

    let mut types = BTreeMap::new();
    for prop in root.get_types()?.iter() {
        let key = text_field(prop.get_key()?, "types[].key")?;
        let value = decode_type_constructor(&prop.get_value()?)?;
        types.insert(key, value);
    }

    let mut type_aliases = BTreeMap::new();
    for prop in root.get_type_aliases()?.iter() {
        let key = text_field(prop.get_key()?, "typeAliases[].key")?;
        let value = decode_type_alias_constructor(&prop.get_value()?)?;
        type_aliases.insert(key, value);
    }

    let mut types_constructors = BTreeMap::new();
    for prop in root.get_types_constructors()?.iter() {
        let key = text_field(prop.get_key()?, "typesConstructors[].key")?;
        let value = decode_types_variant_constructors(&prop.get_value()?)?;
        types_constructors.insert(key, value);
    }

    let mut values = BTreeMap::new();
    for prop in root.get_values()?.iter() {
        let key = text_field(prop.get_key()?, "values[].key")?;
        let value = decode_value_constructor(&prop.get_value()?)?;
        values.insert(key, value);
    }

    let mut accessors = BTreeMap::new();
    for prop in root.get_accessors()?.iter() {
        let key = text_field(prop.get_key()?, "accessors[].key")?;
        let value = decode_accessors_map(&prop.get_value()?)?;
        accessors.insert(key, value);
    }

    let references = decode_references(&root.get_references()?)?;

    Ok(ModuleInterface {
        name,
        package,
        src_path,
        is_internal,
        contains_echo,
        required_version: cache_required,
        line_numbers,
        documentation,
        types,
        type_aliases,
        types_constructors,
        values,
        accessors,
        references,
    })
}

// ---------------------------------------------------------------------------
// Version
// ---------------------------------------------------------------------------

fn decode_version(reader: &version::Reader<'_>) -> Version {
    Version {
        major: reader.get_major(),
        minor: reader.get_minor(),
        patch: reader.get_patch(),
    }
}

// ---------------------------------------------------------------------------
// LineNumbers / Character
// ---------------------------------------------------------------------------

fn decode_line_numbers(reader: &line_numbers::Reader<'_>) -> Result<LineNumbers, GleamCacheError> {
    let starts = reader.get_line_starts()?;
    let mut line_starts = Vec::with_capacity(starts.len() as usize);
    for v in starts.iter() {
        line_starts.push(v);
    }
    let mapping_reader = reader.get_mapping()?;
    let mut mapping = Vec::with_capacity(mapping_reader.len() as usize);
    for ch in mapping_reader.iter() {
        mapping.push(Character {
            byte_index: ch.get_byte_index(),
            length_utf8: ch.get_length_utf8(),
            length_utf16: ch.get_length_utf16(),
        });
    }
    Ok(LineNumbers {
        line_starts,
        length: reader.get_length(),
        mapping,
    })
}

// ---------------------------------------------------------------------------
// Text helpers
// ---------------------------------------------------------------------------

fn text_field(
    reader: capnp::text::Reader<'_>,
    field: &'static str,
) -> Result<String, GleamCacheError> {
    reader
        .to_str()
        .map(|s| s.to_owned())
        .map_err(|e| GleamCacheError::InvalidUtf8 {
            field,
            detail: e.to_string(),
        })
}

/// Decode a text field that is empty-means-None, like documentation and
/// deprecated fields in the schema.
fn optional_text_field(
    reader: capnp::text::Reader<'_>,
    field: &'static str,
) -> Result<Option<String>, GleamCacheError> {
    let s = reader.to_str().map_err(|e| GleamCacheError::InvalidUtf8 {
        field,
        detail: e.to_string(),
    })?;
    if s.is_empty() {
        Ok(None)
    } else {
        Ok(Some(s.to_owned()))
    }
}

fn decode_text_list(
    reader: capnp::text_list::Reader<'_>,
    field: &'static str,
) -> Result<Vec<String>, GleamCacheError> {
    let mut out = Vec::with_capacity(reader.len() as usize);
    for item in reader.iter() {
        out.push(text_field(item?, field)?);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// SrcSpan
// ---------------------------------------------------------------------------

fn decode_src_span(reader: &src_span::Reader<'_>) -> SrcSpan {
    SrcSpan {
        start: reader.get_start(),
        end: reader.get_end(),
    }
}

// ---------------------------------------------------------------------------
// Publicity
// ---------------------------------------------------------------------------

fn decode_publicity(reader: &publicity::Reader<'_>) -> Result<Publicity, GleamCacheError> {
    use publicity::Which;
    Ok(
        match reader.which().map_err(|_| GleamCacheError::InvalidUnion {
            schema_node: "Publicity",
        })? {
            Which::Public(()) => Publicity::Public,
            Which::Private(()) => Publicity::Private,
            Which::Internal(opt_reader) => {
                use option::Which as OW;
                let span = match opt_reader?
                    .which()
                    .map_err(|_| GleamCacheError::InvalidUnion {
                        schema_node: "Publicity.Internal.Option",
                    })? {
                    OW::None(()) => None,
                    OW::Some(span_reader) => Some(decode_src_span(&span_reader?)),
                };
                Publicity::Internal { span }
            }
        },
    )
}

// ---------------------------------------------------------------------------
// Type
// ---------------------------------------------------------------------------

fn decode_type(reader: &type_::Reader<'_>) -> Result<Type, GleamCacheError> {
    use schema::type_::Which;
    Ok(
        match reader.which().map_err(|_| GleamCacheError::InvalidUnion {
            schema_node: "Type",
        })? {
            Which::App(app) => decode_type_app(&app)?,
            Which::Fn(f) => {
                let args_reader = f.get_arguments()?;
                let mut arguments = Vec::with_capacity(args_reader.len() as usize);
                for r in args_reader.iter() {
                    arguments.push(decode_type(&r)?);
                }
                let return_ = Box::new(decode_type(&f.get_return()?)?);
                Type::Fn { arguments, return_ }
            }
            Which::Var(v) => Type::Var { id: v.get_id() },
            Which::Tuple(tup) => {
                let elems_reader = tup.get_elements()?;
                let mut elements = Vec::with_capacity(elems_reader.len() as usize);
                for r in elems_reader.iter() {
                    elements.push(decode_type(&r)?);
                }
                Type::Tuple { elements }
            }
        },
    )
}

fn decode_type_app(reader: &schema::type_::app::Reader<'_>) -> Result<Type, GleamCacheError> {
    let name = text_field(reader.get_name()?, "Type.App.name")?;
    let module = text_field(reader.get_module()?, "Type.App.module")?;
    let package = text_field(reader.get_package()?, "Type.App.package")?;
    let params_reader = reader.get_parameters()?;
    let mut arguments = Vec::with_capacity(params_reader.len() as usize);
    for r in params_reader.iter() {
        arguments.push(decode_type(&r)?);
    }
    let inferred_variant = decode_inferred_variant(&reader.get_inferred_variant()?)?;
    let publicity = decode_publicity(&reader.get_publicity()?)?;
    Ok(Type::App {
        name,
        module,
        package,
        arguments,
        inferred_variant,
        publicity,
    })
}

fn decode_type_list(
    reader: capnp::struct_list::Reader<'_, type_::Owned>,
) -> Result<Vec<Type>, GleamCacheError> {
    let mut out = Vec::with_capacity(reader.len() as usize);
    for r in reader.iter() {
        out.push(decode_type(&r)?);
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// InferredVariant
// ---------------------------------------------------------------------------

fn decode_inferred_variant(
    reader: &inferred_variant::Reader<'_>,
) -> Result<InferredVariant, GleamCacheError> {
    use inferred_variant::Which;
    Ok(
        match reader.which().map_err(|_| GleamCacheError::InvalidUnion {
            schema_node: "InferredVariant",
        })? {
            Which::Unknown(()) => InferredVariant::Unknown,
            Which::Inferred(v) => InferredVariant::Inferred(v),
        },
    )
}

// ---------------------------------------------------------------------------
// TypeConstructor
// ---------------------------------------------------------------------------

fn decode_type_constructor(
    reader: &type_constructor::Reader<'_>,
) -> Result<TypeConstructor, GleamCacheError> {
    let type_ = decode_type(&reader.get_type()?)?;
    let params_reader = reader.get_parameters()?;
    let mut parameters = Vec::with_capacity(params_reader.len() as usize);
    for r in params_reader.iter() {
        parameters.push(decode_type(&r)?);
    }
    Ok(TypeConstructor {
        publicity: decode_publicity(&reader.get_publicity()?)?,
        module: text_field(reader.get_module()?, "TypeConstructor.module")?,
        type_,
        parameters,
        deprecated: optional_text_field(reader.get_deprecated()?, "TypeConstructor.deprecated")?,
        origin: decode_src_span(&reader.get_origin()?),
        documentation: optional_text_field(
            reader.get_documentation()?,
            "TypeConstructor.documentation",
        )?,
    })
}

// ---------------------------------------------------------------------------
// TypeAliasConstructor
// ---------------------------------------------------------------------------

fn decode_type_alias_constructor(
    reader: &type_alias_constructor::Reader<'_>,
) -> Result<TypeAliasConstructor, GleamCacheError> {
    let type_ = decode_type(&reader.get_type()?)?;
    let params_reader = reader.get_parameters()?;
    let mut parameters = Vec::with_capacity(params_reader.len() as usize);
    for r in params_reader.iter() {
        parameters.push(decode_type(&r)?);
    }
    Ok(TypeAliasConstructor {
        publicity: decode_publicity(&reader.get_publicity()?)?,
        module: text_field(reader.get_module()?, "TypeAliasConstructor.module")?,
        type_,
        arity: reader.get_arity(),
        deprecation: optional_text_field(
            reader.get_deprecation()?,
            "TypeAliasConstructor.deprecation",
        )?,
        documentation: optional_text_field(
            reader.get_documentation()?,
            "TypeAliasConstructor.documentation",
        )?,
        origin: decode_src_span(&reader.get_origin()?),
        parameters,
    })
}

// ---------------------------------------------------------------------------
// TypesVariantConstructors
// ---------------------------------------------------------------------------

fn decode_types_variant_constructors(
    reader: &types_variant_constructors::Reader<'_>,
) -> Result<TypesVariantConstructors, GleamCacheError> {
    let variants_reader = reader.get_variants()?;
    let mut variants = Vec::with_capacity(variants_reader.len() as usize);
    for r in variants_reader.iter() {
        variants.push(decode_type_value_constructor(&r)?);
    }
    let ids_reader = reader.get_type_parameters_ids()?;
    let mut type_parameters_ids = Vec::with_capacity(ids_reader.len() as usize);
    for id in ids_reader.iter() {
        type_parameters_ids.push(id);
    }
    Ok(TypesVariantConstructors {
        variants,
        type_parameters_ids,
        opaque: reader.get_opaque(),
    })
}

fn decode_type_value_constructor(
    reader: &type_value_constructor::Reader<'_>,
) -> Result<TypeValueConstructor, GleamCacheError> {
    let name = text_field(reader.get_name()?, "TypeValueConstructor.name")?;
    let params_reader = reader.get_parameters()?;
    let mut parameters = Vec::with_capacity(params_reader.len() as usize);
    for r in params_reader.iter() {
        parameters.push(decode_type_value_constructor_parameter(&r)?);
    }
    Ok(TypeValueConstructor {
        name,
        parameters,
        documentation: optional_text_field(
            reader.get_documentation()?,
            "TypeValueConstructor.documentation",
        )?,
    })
}

fn decode_type_value_constructor_parameter(
    reader: &type_value_constructor_parameter::Reader<'_>,
) -> Result<TypeValueConstructorParameter, GleamCacheError> {
    let type_ = decode_type(&reader.get_type()?)?;
    let label = optional_text_field(reader.get_label()?, "TypeValueConstructorParameter.label")?;
    let documentation = optional_text_field(
        reader.get_documentation()?,
        "TypeValueConstructorParameter.documentation",
    )?;
    Ok(TypeValueConstructorParameter {
        type_,
        label,
        documentation,
    })
}

// ---------------------------------------------------------------------------
// ValueConstructor / ValueVariant
// ---------------------------------------------------------------------------

fn decode_value_constructor(
    reader: &value_constructor::Reader<'_>,
) -> Result<ValueConstructor, GleamCacheError> {
    let type_ = decode_type(&reader.get_type()?)?;
    let variant = decode_value_variant(&reader.get_variant()?)?;
    let publicity = decode_publicity(&reader.get_publicity()?)?;
    let deprecated = optional_text_field(reader.get_deprecated()?, "ValueConstructor.deprecated")?;
    Ok(ValueConstructor {
        publicity,
        type_,
        variant,
        deprecated,
    })
}

fn decode_value_variant(
    reader: &value_constructor_variant::Reader<'_>,
) -> Result<ValueVariant, GleamCacheError> {
    use value_constructor_variant::Which;
    Ok(
        match reader.which().map_err(|_| GleamCacheError::InvalidUnion {
            schema_node: "ValueConstructorVariant",
        })? {
            Which::ModuleConstant(c) => decode_module_constant(&c)?,
            Which::ModuleFn(f) => decode_module_fn(&f)?,
            Which::Record(r) => decode_record(&r)?,
        },
    )
}

fn decode_module_constant(
    reader: &value_constructor_variant::module_constant::Reader<'_>,
) -> Result<ValueVariant, GleamCacheError> {
    Ok(ValueVariant::ModuleConstant {
        literal: decode_constant(&reader.get_literal()?)?,
        location: decode_src_span(&reader.get_location()?),
        module: text_field(reader.get_module()?, "ModuleConstant.module")?,
        name: text_field(reader.get_name()?, "ModuleConstant.name")?,
        documentation: optional_text_field(
            reader.get_documentation()?,
            "ModuleConstant.documentation",
        )?,
        implementations: decode_implementations(reader.get_implementations()?),
    })
}

fn decode_module_fn(
    reader: &value_constructor_variant::module_fn::Reader<'_>,
) -> Result<ValueVariant, GleamCacheError> {
    let purity = decode_purity(&reader.get_purity()?)?;
    Ok(ValueVariant::ModuleFn {
        name: text_field(reader.get_name()?, "ModuleFn.name")?,
        field_map: decode_optional_field_map(&reader.get_field_map()?)?,
        module: text_field(reader.get_module()?, "ModuleFn.module")?,
        arity: reader.get_arity(),
        location: decode_src_span(&reader.get_location()?),
        documentation: optional_text_field(reader.get_documentation()?, "ModuleFn.documentation")?,
        implementations: decode_implementations(reader.get_implementations()?),
        external_erlang: decode_optional_external(&reader.get_external_erlang()?)?,
        external_javascript: decode_optional_external(&reader.get_external_javascript()?)?,
        purity,
    })
}

fn decode_record(
    reader: &value_constructor_variant::record::Reader<'_>,
) -> Result<ValueVariant, GleamCacheError> {
    Ok(ValueVariant::Record {
        name: text_field(reader.get_name()?, "Record.name")?,
        arity: reader.get_arity(),
        field_map: decode_optional_field_map(&reader.get_field_map()?)?,
        location: decode_src_span(&reader.get_location()?),
        module: text_field(reader.get_module()?, "Record.module")?,
        constructors_count: reader.get_constructors_count(),
        documentation: optional_text_field(reader.get_documentation()?, "Record.documentation")?,
        constructor_index: reader.get_constructor_index(),
    })
}

// ---------------------------------------------------------------------------
// Purity
// ---------------------------------------------------------------------------

fn decode_purity(reader: &purity::Reader<'_>) -> Result<Purity, GleamCacheError> {
    use purity::Which;
    Ok(
        match reader.which().map_err(|_| GleamCacheError::InvalidUnion {
            schema_node: "Purity",
        })? {
            Which::Pure(()) => Purity::Pure,
            Which::TrustedPure(()) => Purity::TrustedPure,
            Which::Impure(()) => Purity::Impure,
            Which::Unknown(()) => Purity::Unknown,
        },
    )
}

// ---------------------------------------------------------------------------
// Implementations
// ---------------------------------------------------------------------------

fn decode_implementations(reader: implementations::Reader<'_>) -> Implementations {
    Implementations {
        gleam: reader.get_gleam(),
        uses_erlang_externals: reader.get_uses_erlang_externals(),
        uses_javascript_externals: reader.get_uses_javascript_externals(),
        can_run_on_erlang: reader.get_can_run_on_erlang(),
        can_run_on_javascript: reader.get_can_run_on_javascript(),
    }
}

// ---------------------------------------------------------------------------
// External
// ---------------------------------------------------------------------------

fn decode_optional_external(
    reader: &option::Reader<'_, external::Owned>,
) -> Result<Option<External>, GleamCacheError> {
    use option::Which;
    Ok(
        match reader.which().map_err(|_| GleamCacheError::InvalidUnion {
            schema_node: "Option(External)",
        })? {
            Which::None(()) => None,
            Which::Some(ext_reader) => {
                let r = ext_reader?;
                Some(External {
                    module: text_field(r.get_module()?, "External.module")?,
                    function: text_field(r.get_function()?, "External.function")?,
                })
            }
        },
    )
}

// ---------------------------------------------------------------------------
// FieldMap
// ---------------------------------------------------------------------------

fn decode_optional_field_map(
    reader: &option::Reader<'_, field_map::Owned>,
) -> Result<Option<FieldMap>, GleamCacheError> {
    use option::Which;
    Ok(
        match reader.which().map_err(|_| GleamCacheError::InvalidUnion {
            schema_node: "Option(FieldMap)",
        })? {
            Which::None(()) => None,
            Which::Some(fm_reader) => {
                let r = fm_reader?;
                let fields_reader = r.get_fields()?;
                let mut fields = Vec::with_capacity(fields_reader.len() as usize);
                for prop in fields_reader.iter() {
                    let key = text_field(prop.get_key()?, "FieldMap.fields[].key")?;
                    let value = prop.get_value()?.get_value();
                    fields.push((key, value));
                }
                Some(FieldMap {
                    arity: r.get_arity(),
                    fields,
                })
            }
        },
    )
}

// ---------------------------------------------------------------------------
// AccessorsMap
// ---------------------------------------------------------------------------

fn decode_accessors_map(
    reader: &accessors_map::Reader<'_>,
) -> Result<AccessorsMap, GleamCacheError> {
    let type_ = decode_type(&reader.get_type()?)?;
    let publicity = decode_publicity(&reader.get_publicity()?)?;

    let shared_reader = reader.get_shared_accessors()?;
    let mut shared_accessors = Vec::with_capacity(shared_reader.len() as usize);
    for prop in shared_reader.iter() {
        let key = text_field(prop.get_key()?, "AccessorsMap.sharedAccessors[].key")?;
        let value = decode_record_accessor(&prop.get_value()?)?;
        shared_accessors.push((key, value));
    }

    let variant_reader = reader.get_variant_specific_accessors()?;
    let mut variant_specific_accessors = Vec::with_capacity(variant_reader.len() as usize);
    for vsa_reader in variant_reader.iter() {
        variant_specific_accessors.push(decode_variant_specific_accessors(&vsa_reader)?);
    }

    let positional_reader = reader.get_positional_accessors()?;
    let mut positional_accessors = Vec::with_capacity(positional_reader.len() as usize);
    for pa_reader in positional_reader.iter() {
        positional_accessors.push(decode_positional_accessors(&pa_reader)?);
    }

    Ok(AccessorsMap {
        type_,
        publicity,
        shared_accessors,
        variant_specific_accessors,
        positional_accessors,
    })
}

fn decode_variant_specific_accessors(
    reader: &variant_specific_accessors::Reader<'_>,
) -> Result<Vec<(String, RecordAccessor)>, GleamCacheError> {
    let inner_reader = reader.get_accessors()?;
    let mut out = Vec::with_capacity(inner_reader.len() as usize);
    for prop in inner_reader.iter() {
        let key = text_field(prop.get_key()?, "VariantSpecificAccessors.accessors[].key")?;
        let value = decode_record_accessor(&prop.get_value()?)?;
        out.push((key, value));
    }
    Ok(out)
}

fn decode_positional_accessors(
    reader: &positional_accessors::Reader<'_>,
) -> Result<Vec<Type>, GleamCacheError> {
    decode_type_list(reader.get_accessors()?)
}

fn decode_record_accessor(
    reader: &record_accessor::Reader<'_>,
) -> Result<RecordAccessor, GleamCacheError> {
    Ok(RecordAccessor {
        type_: decode_type(&reader.get_type()?)?,
        index: reader.get_index(),
        label: text_field(reader.get_label()?, "RecordAccessor.label")?,
        documentation: optional_text_field(
            reader.get_documentation()?,
            "RecordAccessor.documentation",
        )?,
    })
}

// ---------------------------------------------------------------------------
// References
// ---------------------------------------------------------------------------

fn decode_references(reader: &references::Reader<'_>) -> Result<References, GleamCacheError> {
    let imported_modules =
        decode_text_list(reader.get_imported_modules()?, "References.importedModules")?;

    let vr_reader = reader.get_value_references()?;
    let mut value_references = Vec::with_capacity(vr_reader.len() as usize);
    for r in vr_reader.iter() {
        value_references.push(decode_reference_map(&r)?);
    }

    let tr_reader = reader.get_type_references()?;
    let mut type_references = Vec::with_capacity(tr_reader.len() as usize);
    for r in tr_reader.iter() {
        type_references.push(decode_reference_map(&r)?);
    }

    Ok(References {
        imported_modules,
        value_references,
        type_references,
    })
}

fn decode_reference_map(
    reader: &reference_map::Reader<'_>,
) -> Result<ReferenceMap, GleamCacheError> {
    let module = text_field(reader.get_module()?, "ReferenceMap.module")?;
    let name = text_field(reader.get_name()?, "ReferenceMap.name")?;
    let refs_reader = reader.get_references()?;
    let mut ref_list = Vec::with_capacity(refs_reader.len() as usize);
    for r in refs_reader.iter() {
        ref_list.push(decode_reference(&r)?);
    }
    Ok(ReferenceMap {
        module,
        name,
        references: ref_list,
    })
}

fn decode_reference(reader: &reference::Reader<'_>) -> Result<Reference, GleamCacheError> {
    let location = decode_src_span(&reader.get_location()?);
    let kind = decode_reference_kind(&reader.get_kind()?)?;
    Ok(Reference { location, kind })
}

fn decode_reference_kind(
    reader: &reference_kind::Reader<'_>,
) -> Result<ReferenceKind, GleamCacheError> {
    use reference_kind::Which;
    Ok(
        match reader.which().map_err(|_| GleamCacheError::InvalidUnion {
            schema_node: "ReferenceKind",
        })? {
            Which::Qualified(()) => ReferenceKind::Qualified,
            Which::Unqualified(()) => ReferenceKind::Unqualified,
            Which::Import(()) => ReferenceKind::Import,
            Which::Definition(()) => ReferenceKind::Definition,
            Which::Alias(()) => ReferenceKind::Alias,
        },
    )
}

// ---------------------------------------------------------------------------
// Constant
// ---------------------------------------------------------------------------

fn decode_constant(reader: &constant::Reader<'_>) -> Result<Constant, GleamCacheError> {
    use constant::Which;
    Ok(
        match reader.which().map_err(|_| GleamCacheError::InvalidUnion {
            schema_node: "Constant",
        })? {
            Which::Int(r) => Constant::Int(text_field(r?, "Constant.int")?),
            Which::Float(r) => Constant::Float(text_field(r?, "Constant.float")?),
            Which::String(r) => Constant::String(text_field(r?, "Constant.string")?),
            Which::Tuple(tup) => {
                let type_ = decode_type(&tup.get_type()?)?;
                let elems_reader = tup.get_elements()?;
                let mut elements = Vec::with_capacity(elems_reader.len() as usize);
                for r in elems_reader.iter() {
                    elements.push(decode_constant(&r)?);
                }
                Constant::Tuple { elements, type_ }
            }
            Which::List(lst) => {
                let type_ = decode_type(&lst.get_type()?)?;
                let elems_reader = lst.get_elements()?;
                let mut elements = Vec::with_capacity(elems_reader.len() as usize);
                for r in elems_reader.iter() {
                    elements.push(decode_constant(&r)?);
                }
                Constant::List { elements, type_ }
            }
            Which::Record(rec) => {
                let type_ = decode_type(&rec.get_type()?)?;
                let tag = text_field(rec.get_tag()?, "Constant.Record.tag")?;
                let args_reader = rec.get_args()?;
                let mut args = Vec::with_capacity(args_reader.len() as usize);
                for r in args_reader.iter() {
                    args.push(decode_constant(&r)?);
                }
                Constant::Record { args, tag, type_ }
            }
            Which::BitArray(segs_reader) => {
                let segs = segs_reader?;
                let mut segments = Vec::with_capacity(segs.len() as usize);
                for r in segs.iter() {
                    segments.push(decode_bit_array_segment(&r)?);
                }
                Constant::BitArray(segments)
            }
            Which::Var(v) => {
                let module = optional_text_field(v.get_module()?, "Constant.Var.module")?;
                let name = text_field(v.get_name()?, "Constant.Var.name")?;
                let type_ = decode_type(&v.get_type()?)?;
                let constructor = Box::new(decode_value_constructor(&v.get_constructor()?)?);
                Constant::Var {
                    module,
                    name,
                    type_,
                    constructor,
                }
            }
            Which::StringConcatenation(sc) => {
                let left = Box::new(decode_constant(&sc.get_left()?)?);
                let right = Box::new(decode_constant(&sc.get_right()?)?);
                Constant::StringConcatenation { left, right }
            }
        },
    )
}

fn decode_bit_array_segment(
    reader: &bit_array_segment::Reader<'_>,
) -> Result<BitArraySegment, GleamCacheError> {
    let value = decode_constant(&reader.get_value()?)?;
    let type_ = decode_type(&reader.get_type()?)?;
    let opts_reader = reader.get_options()?;
    let mut options = Vec::with_capacity(opts_reader.len() as usize);
    for r in opts_reader.iter() {
        options.push(decode_bit_array_segment_option(&r)?);
    }
    Ok(BitArraySegment {
        value,
        options,
        type_,
    })
}

fn decode_bit_array_segment_option(
    reader: &bit_array_segment_option::Reader<'_>,
) -> Result<BitArraySegmentOption, GleamCacheError> {
    use bit_array_segment_option::Which;
    Ok(
        match reader.which().map_err(|_| GleamCacheError::InvalidUnion {
            schema_node: "BitArraySegmentOption",
        })? {
            Which::Bytes(()) => BitArraySegmentOption::Bytes,
            Which::Integer(()) => BitArraySegmentOption::Integer,
            Which::Float(()) => BitArraySegmentOption::Float,
            Which::Bits(()) => BitArraySegmentOption::Bits,
            Which::Utf8(()) => BitArraySegmentOption::Utf8,
            Which::Utf16(()) => BitArraySegmentOption::Utf16,
            Which::Utf32(()) => BitArraySegmentOption::Utf32,
            Which::Utf8Codepoint(()) => BitArraySegmentOption::Utf8Codepoint,
            Which::Utf16Codepoint(()) => BitArraySegmentOption::Utf16Codepoint,
            Which::Utf32Codepoint(()) => BitArraySegmentOption::Utf32Codepoint,
            Which::Signed(()) => BitArraySegmentOption::Signed,
            Which::Unsigned(()) => BitArraySegmentOption::Unsigned,
            Which::Big(()) => BitArraySegmentOption::Big,
            Which::Little(()) => BitArraySegmentOption::Little,
            Which::Native(()) => BitArraySegmentOption::Native,
            Which::Size(s) => {
                let value = decode_constant(&s.get_value()?)?;
                BitArraySegmentOption::Size {
                    value,
                    short_form: s.get_short_form(),
                }
            }
            Which::Unit(u) => BitArraySegmentOption::Unit {
                value: u.get_value(),
                short_form: u.get_short_form(),
            },
        },
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::decode_constant;
    use crate::cache_schema::schema_capnp::constant;
    use crate::types::Constant;
    use capnp::message::Builder;

    /// Build a Constant::Var capnp message with the given module string
    /// (empty string = local reference, non-empty = qualified reference)
    /// and return it serialized to a byte vec.
    fn build_var_constant_bytes(module: &str, name: &str) -> Vec<u8> {
        let mut msg = Builder::new_default();
        {
            let root: constant::Builder<'_> = msg.init_root();
            let mut var = root.init_var();
            var.reborrow().set_module(module);
            var.reborrow().set_name(name);
            // type_, constructor: left as default (null pointers decode to
            // zero-value structs; type_ defaults to Var{id:0}, constructor
            // defaults to ModuleConstant with all empty fields, which
            // decode_value_constructor handles cleanly).
        }
        let mut buf = Vec::new();
        capnp::serialize::write_message(&mut buf, &msg)
            .expect("write_message should not fail for a heap-backed builder");
        buf
    }

    fn decode_constant_from_bytes(bytes: &[u8]) -> Constant {
        let reader =
            capnp::serialize::read_message(&mut &*bytes, capnp::message::ReaderOptions::new())
                .expect("read_message should succeed on bytes we just wrote");
        let root = reader
            .get_root::<constant::Reader<'_>>()
            .expect("get_root should succeed on a valid constant message");
        decode_constant(&root).expect("decode_constant should succeed on a valid Var message")
    }

    /// An empty-string module field on a Var constant decodes to `None`
    /// (local, same-module reference).
    ///
    /// Regression guard for the `optional_text_field` fix: the old
    /// `text_field` call decoded "" as `Some("")`.
    #[test]
    fn constant_var_local_module_decodes_as_none() {
        let bytes = build_var_constant_bytes("", "some_const");
        let decoded = decode_constant_from_bytes(&bytes);
        let Constant::Var { module, name, .. } = decoded else {
            unreachable!("expected Constant::Var");
        };
        assert_eq!(module, None, "local ref: module must be None");
        assert_eq!(name, "some_const");
    }

    /// A non-empty module field on a Var constant decodes to
    /// `Some(module_name)` (qualified, cross-module reference).
    #[test]
    fn constant_var_qualified_module_decodes_as_some() {
        let bytes = build_var_constant_bytes("themod", "some_const");
        let decoded = decode_constant_from_bytes(&bytes);
        let Constant::Var { module, name, .. } = decoded else {
            unreachable!("expected Constant::Var");
        };
        assert_eq!(
            module,
            Some("themod".to_owned()),
            "qualified ref: module must be Some"
        );
        assert_eq!(name, "some_const");
    }
}
