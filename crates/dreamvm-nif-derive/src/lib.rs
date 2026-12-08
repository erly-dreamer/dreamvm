#![forbid(unsafe_code)]

//! Derive macros and attributes for the typed Rust and BEAM boundary.
//!
//! Generates direct `Encode` (`BeamEncode`) and `Decode` (`BeamDecode`)
//! implementations for Rust structs and enums, plus typed `Request` bindings,
//! `#[resource]` registrations, and `#[beam_module]` imports. Each macro
//! resolves its generated runtime paths through `dreamvm` when invoked
//! from the SDK facade or through `dreamvm-nif` / `dreamvm-resources` for
//! direct component consumers, preserving Cargo dependency renames.
//!
//! # Quick start
//!
//! ```ignore
//! use dreamvm::prelude::*;
//!
//! #[derive(Encode, Decode)]
//! struct Config {
//!     pool_size: u32,
//!     label: Option<String>,
//! }
//!
//! #[derive(Encode, Decode)]
//! enum Reply {
//!     Ok,
//!     Error { reason: String },
//! }
//! // `Ok` encodes as the atom `ok`; `Error { reason }` as `{error, #{reason => ...}}`.
//! ```
//!
//! # Optional map fields
//!
//! A derived map omits a field for `None` and accepts its absence on decode
//! when the field is spelled `Option<T>` (or `std::option::Option<T>`,
//! `core::option::Option<T>`). A derive sees tokens, not resolved types, so a
//! type alias that stands for an `Option` is an ordinary field: `None`
//! encodes as the atom `nil` and the key is required on decode. Spell the
//! field `Option<T>` to make it optional on the wire.

//! An Elixir struct uses `#[term(elixir_struct = "MyApp.User")]` on a named
//! struct. Every declared field is written, including `nil` for
//! `Option::None`. Decode requires the exact module atom and every declared
//! key except fields annotated `#[term(default)]`.

mod beam_codec;
mod inspect_derive;

use heck::ToSnakeCase;
use proc_macro::TokenStream;
use proc_macro_crate::{FoundCrate, crate_name};
use proc_macro2::{Delimiter, Span, TokenStream as TokenStream2, TokenTree};
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::visit::Visit;
use syn::{
    Data, DeriveInput, Fields, ForeignItemFn, Ident, LitStr, ReturnType, Token, Type, Visibility,
    parse_macro_input, spanned::Spanned,
};

#[derive(Clone, Copy)]
enum SdkComponent {
    Nif,
    Messaging,
    Resources,
}

#[derive(Clone, Copy)]
enum ExpansionTarget {
    Component,
    NativeFacade,
}

fn native_facade_path() -> TokenStream2 {
    crate_name("dreamvm")
        .map(|found| found_crate_path(found, "dreamvm"))
        .unwrap_or_else(|_| quote!(::dreamvm))
}

fn dev_reload_crate_path(target: ExpansionTarget) -> Option<TokenStream2> {
    if matches!(target, ExpansionTarget::NativeFacade) {
        let facade = native_facade_path();
        return Some(quote!(#facade::__private::dev_reload));
    }
    crate_name("dreamvm-host-runtime").ok().map(|found| {
        let hr = found_crate_path(found, "dreamvm_host_runtime");
        quote!(#hr::dev_reload)
    })
}

fn sdk_component_path(component: SdkComponent, target: ExpansionTarget) -> TokenStream2 {
    if matches!(target, ExpansionTarget::NativeFacade) {
        let facade = native_facade_path();
        return match component {
            SdkComponent::Nif => quote!(#facade::__private::nif),
            SdkComponent::Messaging => quote!(#facade::__private::nif::__private),
            SdkComponent::Resources => quote!(#facade::__private::resources),
        };
    }

    match component {
        SdkComponent::Nif => crate_name("dreamvm-nif")
            .map(|found| found_crate_path(found, "dreamvm_nif"))
            .unwrap_or_else(|_| quote!(::dreamvm_nif)),
        SdkComponent::Messaging => crate_name("dreamvm-nif")
            .map(|found| {
                let nif = found_crate_path(found, "dreamvm_nif");
                quote!(#nif::__private)
            })
            .unwrap_or_else(|_| quote!(::dreamvm_nif::__private)),
        SdkComponent::Resources => crate_name("dreamvm-nif")
            .ok()
            .map(|found| {
                let nif = found_crate_path(found, "dreamvm_nif");
                quote!(#nif::__private::resources)
            })
            .or_else(|| {
                crate_name("dreamvm-resources")
                    .ok()
                    .map(|found| found_crate_path(found, "dreamvm_resources"))
            })
            .unwrap_or_else(|| quote!(::dreamvm_resources)),
    }
}

fn found_crate_path(found: FoundCrate, canonical: &str) -> TokenStream2 {
    let name = match found {
        FoundCrate::Itself => canonical.to_owned(),
        FoundCrate::Name(name) => name,
    };
    // A Cargo dependency alias may be a Rust keyword (`type`), which only
    // resolves in source as a raw identifier (`r#type`).
    let ident = match syn::parse_str::<Ident>(&name) {
        Ok(ident) => ident,
        Err(_) => Ident::new_raw(&name, Span::call_site()),
    };
    quote!(::#ident)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MapKeyKind {
    Atom,
    Binary,
}

/// Parsed `#[term(...)]` options on a container, field, or variant.
#[derive(Default)]
struct TermAttrs {
    rename: Option<syn::LitStr>,
    tag: Option<String>,
    tuple: bool,
    default: bool,
    byte_list: bool,
    keys: Option<MapKeyKind>,
    elixir_struct: Option<LitStr>,
    open_map: bool,
}

const MAX_ATOM_CHARACTERS: usize = 255;

fn check_atom_length(name: &str, spanned: &impl quote::ToTokens) -> syn::Result<()> {
    if name.chars().count() > MAX_ATOM_CHARACTERS {
        return Err(syn::Error::new_spanned(
            spanned,
            format!("a BEAM atom is at most {MAX_ATOM_CHARACTERS} characters"),
        ));
    }
    Ok(())
}

fn parse_wire_name(meta: &syn::meta::ParseNestedMeta<'_>) -> syn::Result<String> {
    let lit = meta.value()?.parse::<syn::LitStr>()?;
    let name = lit.value();
    check_atom_length(&name, &lit)?;
    Ok(name)
}

fn parse_term_attrs(attrs: &[syn::Attribute]) -> syn::Result<TermAttrs> {
    let mut out = TermAttrs::default();
    for attr in attrs {
        if !attr.path().is_ident("term") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("tuple") {
                if out.tuple {
                    return Err(meta.error("duplicate `tuple` option"));
                }
                out.tuple = true;
            } else if meta.path.is_ident("default") {
                if out.default {
                    return Err(meta.error("duplicate `default` option"));
                }
                out.default = true;
            } else if meta.path.is_ident("open_map") {
                if out.open_map {
                    return Err(meta.error("duplicate `open_map` option"));
                }
                out.open_map = true;
            } else if meta.path.is_ident("byte_list") {
                if out.byte_list {
                    return Err(meta.error("duplicate `byte_list` option"));
                }
                out.byte_list = true;
            } else if meta.path.is_ident("rename") {
                if out.rename.is_some() {
                    return Err(meta.error("duplicate `rename` option"));
                }
                let lit = meta.value()?.parse::<syn::LitStr>()?;
                out.rename = Some(lit);
            } else if meta.path.is_ident("tag") {
                if out.tag.is_some() {
                    return Err(meta.error("duplicate `tag` option"));
                }
                out.tag = Some(parse_wire_name(&meta)?);
            } else if meta.path.is_ident("elixir_struct") {
                if out.elixir_struct.is_some() {
                    return Err(meta.error("duplicate `elixir_struct` option"));
                }
                let lit = meta.value()?.parse::<LitStr>()?;
                let mut module = lit.value();
                if !module.starts_with("Elixir.") {
                    module.insert_str(0, "Elixir.");
                }
                check_atom_length(&module, &lit)?;
                if !is_valid_module(&module) {
                    return Err(syn::Error::new_spanned(lit, "invalid Elixir module name"));
                }
                out.elixir_struct = Some(LitStr::new(&module, lit.span()));
            } else if meta.path.is_ident("keys") {
                if out.keys.is_some() {
                    return Err(meta.error("duplicate `keys` option"));
                }
                let lit = meta.value()?.parse::<syn::LitStr>()?;
                match lit.value().as_str() {
                    "atom" => out.keys = Some(MapKeyKind::Atom),
                    "binary" => out.keys = Some(MapKeyKind::Binary),
                    _ => {
                        return Err(syn::Error::new_spanned(
                            lit,
                            "`keys` must be \"atom\" or \"binary\"",
                        ));
                    }
                }
            } else {
                return Err(meta.error(
                    "unknown `#[term(...)]` option; recognized options are `tuple`, \
                     `tag = \"...\"`, `rename = \"...\"`, `keys = \"...\"`, `default`, \
                     `byte_list`, `elixir_struct = \"...\"`, and `open_map`, each valid only where the derive supports it",
                ));
            }
            Ok(())
        })?;
    }
    Ok(out)
}

fn validate_unique_map_fields(
    fields: &syn::punctuated::Punctuated<syn::Field, Token![,]>,
    binary_keys: bool,
) -> syn::Result<()> {
    let mut names = std::collections::HashSet::new();
    for field in fields {
        let ident = field.ident.as_ref().expect("named field has an identifier");
        let attrs = parse_term_attrs(&field.attrs)?;
        let name = wire_name_for_key(&attrs, ident, binary_keys)?;
        if !names.insert(name.clone()) {
            return Err(syn::Error::new_spanned(
                field,
                format!(
                    "more than one field uses the BEAM map key `{name}`; give each field a unique `#[term(rename = \"...\")]`"
                ),
            ));
        }
    }
    Ok(())
}

fn validate_unique_variant_tags(
    variants: &syn::punctuated::Punctuated<syn::Variant, Token![,]>,
) -> syn::Result<()> {
    let mut atoms = std::collections::HashSet::new();
    let mut tuples = std::collections::HashSet::new();
    for variant in variants {
        let attrs = parse_term_attrs(&variant.attrs)?;
        let tag = match &attrs.rename {
            Some(lit) => {
                let name = lit.value();
                check_atom_length(&name, lit)?;
                name
            }
            None => checked_wire_name(&variant.ident)?,
        };
        let names = if matches!(variant.fields, Fields::Unit) {
            &mut atoms
        } else {
            &mut tuples
        };
        if !names.insert(tag.clone()) {
            let shape = if matches!(variant.fields, Fields::Unit) {
                "atom"
            } else {
                "tagged-tuple"
            };
            return Err(syn::Error::new_spanned(
                variant,
                format!(
                    "more than one {shape} variant uses the BEAM tag `{tag}`; give each variant a unique `#[term(rename = \"...\")]`"
                ),
            ));
        }
    }
    Ok(())
}

fn validate_term_attribute_locations(input: &DeriveInput) -> syn::Result<()> {
    let container = parse_term_attrs(&input.attrs)?;
    if let Some(module) = &container.elixir_struct {
        let Data::Struct(syn::DataStruct {
            fields: Fields::Named(fields),
            ..
        }) = &input.data
        else {
            return Err(syn::Error::new_spanned(
                module,
                "`elixir_struct` requires a named struct",
            ));
        };
        if container.tuple || container.tag.is_some() || container.keys == Some(MapKeyKind::Binary)
        {
            return Err(syn::Error::new_spanned(
                module,
                "`elixir_struct` requires an atom-keyed map",
            ));
        }
        for field in &fields.named {
            let ident = field.ident.as_ref().expect("named field");
            let attrs = parse_term_attrs(&field.attrs)?;
            if rust_identifier(ident) == "__struct__"
                || wire_name_for_key(&attrs, ident, false)? == "__struct__"
            {
                return Err(syn::Error::new_spanned(
                    field,
                    "`__struct__` is reserved for the Elixir module tag",
                ));
            }
        }
    }
    match &input.data {
        Data::Struct(data) => {
            if container.rename.is_some() || container.default || container.byte_list {
                return Err(syn::Error::new_spanned(
                    input,
                    "a struct supports `#[term(tuple)]`, `#[term(tag = \"...\")]`, or `#[term(keys = \"...\")]`; `rename`, `default`, and `byte_list` belong on fields",
                ));
            }
            let tuple_shaped = is_tuple_shaped(&container, &data.fields);
            if container.open_map && tuple_shaped {
                return Err(syn::Error::new_spanned(
                    input,
                    "`#[term(open_map)]` applies only to map-shaped request structs",
                ));
            }
            if container.keys.is_some() && tuple_shaped {
                return Err(syn::Error::new_spanned(
                    input,
                    "`#[term(keys = \"...\")]` applies only to map-shaped structs, not tuple-shaped structs",
                ));
            }
            if container.keys.is_some() && !matches!(data.fields, Fields::Named(_)) {
                return Err(syn::Error::new_spanned(
                    input,
                    "`#[term(keys = \"...\")]` applies only to structs with named fields",
                ));
            }
            validate_field_attribute_locations(&data.fields, tuple_shaped)?;
        }
        Data::Enum(data) => {
            if container.rename.is_some()
                || container.tag.is_some()
                || container.tuple
                || container.default
                || container.byte_list
                || container.open_map
            {
                return Err(syn::Error::new_spanned(
                    input,
                    "an enum container supports only `#[term(keys = \"...\")]`; put `rename` or `tuple` on individual variants",
                ));
            }
            if container.keys.is_some() {
                let has_map_variant = data.variants.iter().any(|v| {
                    let v_attrs = parse_term_attrs(&v.attrs).unwrap_or_default();
                    matches!(v.fields, Fields::Named(_)) && !v_attrs.tuple
                });
                if !has_map_variant {
                    return Err(syn::Error::new_spanned(
                        input,
                        "`#[term(keys = \"...\")]` on an enum requires at least one map-shaped named variant (not `#[term(tuple)]`)",
                    ));
                }
            }
            for variant in &data.variants {
                let attrs = parse_term_attrs(&variant.attrs)?;
                if attrs.tag.is_some()
                    || attrs.default
                    || attrs.byte_list
                    || attrs.elixir_struct.is_some()
                    || attrs.open_map
                {
                    return Err(syn::Error::new_spanned(
                        variant,
                        "an enum variant supports `#[term(rename = \"...\")]`, `#[term(keys = \"...\")]`, and, for a named variant, `#[term(tuple)]`",
                    ));
                }
                if attrs.tuple && !matches!(variant.fields, Fields::Named(_)) {
                    return Err(syn::Error::new_spanned(
                        variant,
                        "`#[term(tuple)]` is only needed on a named enum variant; a unit variant encodes as a bare atom and an unnamed variant is already a tagged tuple",
                    ));
                }
                if attrs.keys.is_some() && !matches!(variant.fields, Fields::Named(_)) {
                    return Err(syn::Error::new_spanned(
                        variant,
                        "`#[term(keys = \"...\")]` applies only to named enum variants with map-shaped fields",
                    ));
                }
                if attrs.keys.is_some() && attrs.tuple {
                    return Err(syn::Error::new_spanned(
                        variant,
                        "`#[term(keys = \"...\")]` and `#[term(tuple)]` are mutually exclusive on a variant",
                    ));
                }
                validate_field_attribute_locations(
                    &variant.fields,
                    attrs.tuple || !matches!(variant.fields, Fields::Named(_)),
                )?;
            }
        }
        Data::Union(_) => {}
    }
    Ok(())
}

fn validate_field_attribute_locations(fields: &Fields, tuple_shaped: bool) -> syn::Result<()> {
    for field in fields {
        let attrs = parse_term_attrs(&field.attrs)?;
        if attrs.elixir_struct.is_some() {
            return Err(syn::Error::new_spanned(
                field,
                "`elixir_struct` belongs on the struct",
            ));
        }
        if attrs.open_map {
            return Err(syn::Error::new_spanned(
                field,
                "`#[term(open_map)]` belongs on a map-shaped request struct",
            ));
        }
        if attrs.keys.is_some() {
            return Err(syn::Error::new_spanned(
                field,
                "`#[term(keys = \"...\")]` belongs on the struct or enum container, not on a field",
            ));
        }
        let has_vec_u8 = contains_vec_u8(&field.ty);
        if has_vec_u8 && !attrs.byte_list {
            return Err(syn::Error::new_spanned(
                field,
                "`Vec<u8>` has BEAM list semantics, not binary semantics; use `Bytes` for binary data, or add `#[term(byte_list)]` if the list shape is intentional",
            ));
        }
        if attrs.byte_list && !has_vec_u8 {
            return Err(syn::Error::new_spanned(
                field,
                "`#[term(byte_list)]` only applies to a field containing `Vec<u8>`",
            ));
        }
        let offending = if tuple_shaped {
            [
                attrs.rename.is_some().then_some("rename = \"...\""),
                attrs.tag.is_some().then_some("tag = \"...\""),
                attrs.tuple.then_some("tuple"),
                attrs.default.then_some("default"),
            ]
            .into_iter()
            .flatten()
            .next()
        } else {
            None
        };
        if let Some(offending) = offending {
            return Err(syn::Error::new_spanned(
                field,
                format!(
                    "`#[term({offending})]` does not apply to a positional tuple field; \
                     tuple fields are positional"
                ),
            ));
        }
        if !tuple_shaped && (attrs.tuple || attrs.tag.is_some()) {
            return Err(syn::Error::new_spanned(
                field,
                "a map field supports `#[term(rename = \"...\")]` or `#[term(default)]`",
            ));
        }
    }
    Ok(())
}

fn contains_vec_u8(ty: &Type) -> bool {
    struct Visitor {
        found: bool,
    }

    impl<'ast> Visit<'ast> for Visitor {
        fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
            if is_vec_u8(path) {
                self.found = true;
                return;
            }
            syn::visit::visit_type_path(self, path);
        }
    }

    let mut visitor = Visitor { found: false };
    visitor.visit_type(ty);
    visitor.found
}

fn is_vec_u8(path: &syn::TypePath) -> bool {
    if path.qself.is_some() {
        return false;
    }

    let segments = &path.path.segments;
    let is_standard_vec = match segments.len() {
        1 => segments[0].ident == "Vec",
        3 => {
            (segments[0].ident == "std" || segments[0].ident == "alloc")
                && segments[1].ident == "vec"
                && segments[2].ident == "Vec"
        }
        _ => false,
    };
    if !is_standard_vec {
        return false;
    }

    let Some(vec) = segments.last() else {
        return false;
    };
    let syn::PathArguments::AngleBracketed(args) = &vec.arguments else {
        return false;
    };
    let Some(syn::GenericArgument::Type(Type::Path(element))) = args.args.first() else {
        return false;
    };
    element.qself.is_none()
        && element.path.segments.len() == 1
        && element.path.segments[0].ident == "u8"
}

fn rust_identifier(ident: &Ident) -> String {
    ident.unraw().to_string()
}

fn inferred_wire_name(ident: &Ident) -> String {
    rust_identifier(ident).to_snake_case()
}

fn checked_wire_name(ident: &Ident) -> syn::Result<String> {
    let name = inferred_wire_name(ident);
    check_atom_length(&name, ident)?;
    Ok(name)
}

fn wire_name_for_key(attrs: &TermAttrs, ident: &Ident, binary_keys: bool) -> syn::Result<String> {
    match &attrs.rename {
        Some(lit) => {
            let name = lit.value();
            if !binary_keys {
                check_atom_length(&name, lit)?;
            }
            Ok(name)
        }
        None => {
            let name = inferred_wire_name(ident);
            if !binary_keys {
                check_atom_length(&name, ident)?;
            }
            Ok(name)
        }
    }
}

/// The `T` of a field spelled `Option<T>`. Only the spelling is recognized: an
/// alias of `Option` is a different path to a derive and is not optional.
fn option_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(tp) = ty else { return None };
    let seg = tp.path.segments.last()?;
    if seg.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &seg.arguments else {
        return None;
    };
    args.args.iter().find_map(|a| match a {
        syn::GenericArgument::Type(t) => Some(t),
        _ => None,
    })
}

fn visit_fields(
    data: &Data,
    mut visit: impl FnMut(&syn::Field) -> syn::Result<()>,
) -> syn::Result<()> {
    match data {
        Data::Struct(data) => {
            for field in &data.fields {
                visit(field)?;
            }
        }
        Data::Enum(data) => {
            for variant in &data.variants {
                for field in &variant.fields {
                    visit(field)?;
                }
            }
        }
        Data::Union(_) => {}
    }
    Ok(())
}

fn bound_codec_fields(
    generics: &mut syn::Generics,
    data: &Data,
    deriving: &Ident,
    trait_toks: &TokenStream2,
    include_defaults: bool,
) -> syn::Result<()> {
    let type_params = generics
        .type_params()
        .map(|parameter| parameter.ident.clone())
        .collect::<Vec<_>>();
    if type_params.is_empty() {
        return Ok(());
    }
    let mut codec_bounds = Vec::<Type>::new();
    let mut default_bounds = Vec::<Type>::new();
    visit_fields(data, |field| {
        let attrs = parse_term_attrs(&field.attrs)?;
        let optional = option_inner(&field.ty);
        let ty = optional.unwrap_or(&field.ty);
        codec_bounds.extend(codec_bound_types(ty, deriving, &type_params));
        if include_defaults
            && attrs.default
            && optional.is_none()
            && type_contains_generic(&field.ty, &type_params)
        {
            default_bounds.push(field.ty.clone());
        }
        Ok(())
    })?;

    if codec_bounds.is_empty() && default_bounds.is_empty() {
        return Ok(());
    }
    let where_clause = generics.make_where_clause();
    for ty in codec_bounds {
        where_clause
            .predicates
            .push(syn::parse_quote!(#ty: #trait_toks));
    }
    for ty in default_bounds {
        where_clause
            .predicates
            .push(syn::parse_quote!(#ty: ::core::default::Default));
    }
    Ok(())
}

fn codec_bound_types(ty: &Type, deriving: &Ident, type_params: &[Ident]) -> Vec<Type> {
    let mut collector = CodecBoundCollector {
        deriving,
        type_params,
        bounds: Vec::new(),
    };
    collector.visit_type(ty);
    collector.bounds
}

struct CodecBoundCollector<'a> {
    deriving: &'a Ident,
    type_params: &'a [Ident],
    bounds: Vec<Type>,
}

impl<'ast> Visit<'ast> for CodecBoundCollector<'_> {
    fn visit_type(&mut self, ty: &'ast Type) {
        if !type_contains_generic(ty, self.type_params) {
            return;
        }
        if !type_contains_recursive_self(ty, self.deriving) {
            self.bounds.push(ty.clone());
            return;
        }
        syn::visit::visit_type(self, ty);
    }

    fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
        if is_recursive_type_path(path, self.deriving) {
            return;
        }
        syn::visit::visit_type_path(self, path);
    }
}

fn type_contains_generic(ty: &Type, type_params: &[Ident]) -> bool {
    let mut visitor = GenericTypeVisitor {
        type_params,
        found: false,
    };
    visitor.visit_type(ty);
    visitor.found
}

struct GenericTypeVisitor<'a> {
    type_params: &'a [Ident],
    found: bool,
}

impl<'ast> Visit<'ast> for GenericTypeVisitor<'_> {
    fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
        if path.qself.is_none()
            && path
                .path
                .segments
                .first()
                .is_some_and(|segment| self.type_params.contains(&segment.ident))
        {
            self.found = true;
            return;
        }
        syn::visit::visit_type_path(self, path);
    }
}

fn type_contains_recursive_self(ty: &Type, deriving: &Ident) -> bool {
    let mut visitor = RecursiveTypeVisitor {
        deriving,
        found: false,
    };
    visitor.visit_type(ty);
    visitor.found
}

struct RecursiveTypeVisitor<'a> {
    deriving: &'a Ident,
    found: bool,
}

impl<'ast> Visit<'ast> for RecursiveTypeVisitor<'_> {
    fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
        if is_recursive_type_path(path, self.deriving) {
            self.found = true;
            return;
        }
        syn::visit::visit_type_path(self, path);
    }
}

fn is_recursive_type_path(path: &syn::TypePath, deriving: &Ident) -> bool {
    if path.qself.is_some() {
        return false;
    }
    let segments = &path.path.segments;
    match (segments.first(), segments.last()) {
        (Some(first), Some(last)) => {
            (segments.len() == 1 && (last.ident == *deriving || last.ident == "Self"))
                || first.ident == "Self"
                || (first.ident == "self" && last.ident == *deriving)
        }
        (None, None) => false,
        _ => unreachable!("a path cannot have only one endpoint"),
    }
}

fn is_tuple_shaped(container: &TermAttrs, fields: &Fields) -> bool {
    !matches!(fields, Fields::Named(_)) || container.tuple || container.tag.is_some()
}

// ===========================================================================
// #[derive(Encode, Decode, BeamEncode, BeamDecode)]
// ===========================================================================

/// Derive `Encode`: write this type directly into any `TermSink`.
#[proc_macro_derive(Encode, attributes(term))]
pub fn derive_encode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    beam_codec::expand_beam_encode(input, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[allow(non_snake_case)]
#[proc_macro_derive(NativeEncode, attributes(term))]
pub fn derive_native_encode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    beam_codec::expand_beam_encode(input, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive `BeamEncode`: alias of [`Encode`].
#[proc_macro_derive(BeamEncode, attributes(term))]
pub fn derive_beam_encode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    beam_codec::expand_beam_encode(input, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[allow(non_snake_case)]
#[proc_macro_derive(NativeBeamEncode, attributes(term))]
pub fn derive_native_beam_encode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    beam_codec::expand_beam_encode(input, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive `Decode`: decode this type directly from a `'turn`-branded `TurnDecoder`.
#[proc_macro_derive(Decode, attributes(term))]
pub fn derive_decode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    beam_codec::expand_beam_decode(input, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[allow(non_snake_case)]
#[proc_macro_derive(NativeDecode, attributes(term))]
pub fn derive_native_decode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    beam_codec::expand_beam_decode(input, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive `BeamDecode`: alias of [`Decode`].
#[proc_macro_derive(BeamDecode, attributes(term))]
pub fn derive_beam_decode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    beam_codec::expand_beam_decode(input, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[allow(non_snake_case)]
#[proc_macro_derive(NativeBeamDecode, attributes(term))]
pub fn derive_native_beam_decode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    beam_codec::expand_beam_decode(input, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

// ===========================================================================
// #[derive(Request)] + #[reply(Type)]
// ===========================================================================

/// Derive `Request`: associate a typed synchronous request with its `#[reply(Type)]`.
#[proc_macro_derive(Request, attributes(reply, term))]
pub fn derive_request(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_request(input, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[allow(non_snake_case)]
#[proc_macro_derive(NativeRequest, attributes(reply, term))]
pub fn derive_native_request(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_request(input, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

// ===========================================================================
// #[derive(Inspect)] + #[inspect(redact | skip | rename = "...")]
// ===========================================================================

/// Derive `Inspect`: render diagnostic state into a `SPACE_DETACHED` `HDR_FLATMAP`
/// on demand, honoring `#[inspect(skip)]` on fields, `#[inspect(redact)]` on
/// fields and enum variants (rendering `{tag, '$redacted'}` for payload
/// variants and `'$redacted'` for unit variants), and `#[inspect(rename = "...")]`
/// on named fields and tagged enum variants. `rename` only changes a rendered
/// name—never a positional tuple element or a redacted unit variant—and
/// container-level `#[inspect(...)]` settings are rejected.
#[proc_macro_derive(Inspect, attributes(inspect))]
pub fn derive_inspect(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    inspect_derive::expand_inspect(input, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[allow(non_snake_case)]
#[proc_macro_derive(NativeInspect, attributes(inspect))]
pub fn derive_native_inspect(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    inspect_derive::expand_inspect(input, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_request(input: DeriveInput, target: ExpansionTarget) -> syn::Result<TokenStream2> {
    let ident = &input.ident;
    let messaging_path = sdk_component_path(SdkComponent::Messaging, target);

    let mut reply_ty: Option<Type> = None;
    for attr in &input.attrs {
        if !attr.path().is_ident("reply") {
            continue;
        }
        if reply_ty.is_some() {
            return Err(syn::Error::new_spanned(
                attr,
                "duplicate `#[reply(...)]`: a request has exactly one reply type",
            ));
        }
        reply_ty = Some(attr.parse_args::<Type>()?);
    }
    let reply_ty = reply_ty.ok_or_else(|| {
        syn::Error::new_spanned(
            ident,
            "`#[derive(Request)]` requires `#[reply(ReplyType)]` naming the reply \
             type, e.g. `#[reply(Pong)]`",
        )
    })?;

    let container = parse_term_attrs(&input.attrs)?;
    let mut tags = Vec::new();
    let mut shape_check = TokenStream2::new();
    match (&input.data, container.elixir_struct.as_ref()) {
        (Data::Struct(data), _) if is_tuple_shaped(&container, &data.fields) => {
            tags.push(match container.tag {
                Some(tag) => tag,
                None => checked_wire_name(ident)?,
            });
        }
        (Data::Struct(_), Some(module)) => {
            tags.push(module.value());
        }
        (Data::Struct(data), None) if !container.open_map => {
            let Fields::Named(fields) = &data.fields else {
                unreachable!("map-shaped structs have named fields");
            };
            let binary_keys = container.keys == Some(MapKeyKind::Binary);
            validate_unique_map_fields(&fields.named, binary_keys)?;
            let mut lookups = Vec::new();
            for field in &fields.named {
                let attrs = parse_term_attrs(&field.attrs)?;
                let name = wire_name_for_key(
                    &attrs,
                    field.ident.as_ref().expect("named field"),
                    binary_keys,
                )?;
                let lookup = if binary_keys {
                    let name = syn::LitByteStr::new(name.as_bytes(), field.span());
                    quote!(__dec.get_binary_map_field(__word, #name))
                } else {
                    quote!({
                        static __KEY: __dreamvm_request_mod::CachedAtomKey =
                            __dreamvm_request_mod::CachedAtomKey::new(#name);
                        static __CACHE: __dreamvm_request_mod::FlatMapFieldCache =
                            __dreamvm_request_mod::FlatMapFieldCache::new();
                        __dec.get_cached_map_field(__word, &__KEY, &__CACHE)
                    })
                };
                lookups.push(quote! {
                    + usize::from(::core::matches!(#lookup, ::core::result::Result::Ok(
                        ::core::option::Option::Some(_)
                    )))
                });
            }
            let max_keys = lookups.len();
            shape_check = quote! {
                fn matches_shape<'__turn>(
                    __dec: &__dreamvm_request_mod::TurnDecoder<'_, '__turn>,
                    __word: __dreamvm_request_mod::BrandWord<'__turn>,
                ) -> bool {
                    let ::core::option::Option::Some(__size) = __dec.map_size(__word) else {
                        return false;
                    };
                    __size <= #max_keys && __size == 0 #(#lookups)*
                }
            };
        }
        (Data::Enum(data), _) => {
            for variant in &data.variants {
                let attrs = parse_term_attrs(&variant.attrs)?;
                tags.push(wire_name_for_key(&attrs, &variant.ident, false)?);
            }
        }
        _ => {}
    }
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        const _: () = {
            #[allow(unused_imports)]
            use #messaging_path as __dreamvm_request_mod;

            impl #impl_generics __dreamvm_request_mod::Request for #ident #ty_generics #where_clause {
                type Reply = #reply_ty;
                const TAGS: &'static [&'static str] = &[#(#tags),*];
                #shape_check
            }
        };
    })
}

// ===========================================================================
// Compile-time `layout_hash: u64` (`ADR 0066`) + `#[resource]` / `#[derive(Resource, Service)]`
// ===========================================================================

/// Token spelling of any syntax node, so the hash sees a canonical form
/// regardless of authored formatting. Tokens are concatenated without the
/// whitespace between them, while a literal keeps its exact spelling: the
/// space inside `"a b"` is part of the value, not of the layout.
fn canonical_token_string(tokens: impl quote::ToTokens) -> String {
    fn push(stream: TokenStream2, out: &mut String) {
        for token in stream {
            match token {
                TokenTree::Group(group) => {
                    let (open, close) = match group.delimiter() {
                        Delimiter::Parenthesis => ("(", ")"),
                        Delimiter::Brace => ("{", "}"),
                        Delimiter::Bracket => ("[", "]"),
                        Delimiter::None => ("", ""),
                    };
                    out.push_str(open);
                    push(group.stream(), out);
                    out.push_str(close);
                }
                TokenTree::Ident(ident) => out.push_str(&ident.to_string()),
                TokenTree::Punct(punct) => out.push(punct.as_char()),
                TokenTree::Literal(literal) => out.push_str(&literal.to_string()),
            }
        }
    }
    let mut out = String::new();
    push(tokens.to_token_stream(), &mut out);
    out
}

/// The declared primitive integer representation of an enum
/// (`#[repr(u8)]`, `#[repr(C, i128)]`, ...), returned fully qualified.
/// Without one, Rust evaluates discriminant initializers as `isize`, so
/// hashing tracks them in `::core::primitive::isize`.
fn enum_repr_type(attrs: &[syn::Attribute]) -> Option<TokenStream2> {
    for attr in attrs {
        if !attr.path().is_ident("repr") {
            continue;
        }
        let args = attr
            .parse_args_with(syn::punctuated::Punctuated::<syn::Meta, Token![,]>::parse_terminated);
        if let Ok(args) = args {
            for arg in args {
                if let syn::Meta::Path(path) = arg
                    && let Some(segment) = path.segments.last()
                {
                    match segment.ident.to_string().as_str() {
                        "u8" | "i8" | "u16" | "i16" | "u32" | "i32" | "u64" | "i64" | "u128"
                        | "i128" | "usize" | "isize" => {
                            // Fully qualified so a local alias (or a crate
                            // named like a primitive) cannot capture it.
                            let ident = &segment.ident;
                            return Some(quote!(::core::primitive::#ident));
                        }
                        _ => {}
                    }
                }
            }
        }
    }
    None
}

fn push_enum_field_steps(steps: &mut Vec<TokenStream2>, fields: &Fields) {
    for (f_idx, field) in fields.iter().enumerate() {
        let f_str = field
            .ident
            .as_ref()
            .map_or_else(|| f_idx.to_string(), |id| id.unraw().to_string());
        let ty_str = canonical_token_string(&field.ty);
        let f_idx_u64 = f_idx as u64;
        steps.push(quote! {
            __h = __h.field(#f_str, #ty_str, #f_idx_u64);
        });
    }
}

fn compute_layout_hash_expr(input: &DeriveInput, resources_ident: &Ident) -> TokenStream2 {
    let ident = &input.ident;
    let ident_str = ident.unraw().to_string();
    let mut steps = Vec::new();
    match &input.data {
        Data::Struct(s) => match &s.fields {
            Fields::Named(named) => {
                for field in &named.named {
                    let f_ident = field.ident.as_ref().expect("named field");
                    let f_str = f_ident.unraw().to_string();
                    let ty_str = canonical_token_string(&field.ty);
                    steps.push(quote! {
                        __h = __h.field(
                            #f_str,
                            #ty_str,
                            ::core::mem::offset_of!(#ident, #f_ident) as u64,
                        );
                    });
                }
            }
            Fields::Unnamed(unnamed) => {
                for (idx, field) in unnamed.unnamed.iter().enumerate() {
                    let member = syn::Index::from(idx);
                    let f_str = idx.to_string();
                    let ty_str = canonical_token_string(&field.ty);
                    steps.push(quote! {
                        __h = __h.field(
                            #f_str,
                            #ty_str,
                            ::core::mem::offset_of!(#ident, #member) as u64,
                        );
                    });
                }
            }
            Fields::Unit => {
                steps.push(quote! { __h = __h.u64(0); });
            }
        },
        Data::Enum(e) => {
            // Explicit discriminants make the variant's stored value visible
            // in memory, so the hash must track it. Variant-level `#[cfg]`
            // makes it too: a disabled variant shifts implicit numbering and
            // must contribute neither a name nor a step. Evaluate authored
            // initializers directly in the declared integer representation
            // (never referencing or casting the variant itself, which would
            // truncate wide reprs, fail on payload or `Drop` enums, and break
            // under variant-level `#[cfg]`), track implicit sequencing in
            // that same type, and hash the full `to_le_bytes()` width. Each
            // variant's block is gated by that variant's own `#[cfg]`.
            let c_like = e.variants.iter().any(|v| v.discriminant.is_some());
            let variant_gated = e.variants.iter().any(|v| {
                v.attrs
                    .iter()
                    .any(|a| a.path().is_ident("cfg") || a.path().is_ident("cfg_attr"))
            });
            let evaluated = c_like || variant_gated;
            // Without a primitive repr, Rust evaluates discriminant initializers
            // as `isize`, so tracking runs in `isize` too.
            let repr_ty =
                enum_repr_type(&input.attrs).unwrap_or_else(|| quote!(::core::primitive::isize));
            if evaluated {
                steps.push(quote! {
                    let mut __next: #repr_ty = 0;
                });
            }
            for (v_idx, variant) in e.variants.iter().enumerate() {
                let v_str = variant.ident.unraw().to_string();
                let v_idx_u64 = v_idx as u64;
                if !evaluated {
                    steps.push(quote! {
                        __h = __h.str(#v_str).u64(#v_idx_u64);
                    });
                    push_enum_field_steps(&mut steps, &variant.fields);
                    continue;
                }
                let discriminant_init = match &variant.discriminant {
                    Some((_, expr)) => quote! { let __v: #repr_ty = (#expr); },
                    None => quote! { let __v: #repr_ty = __next; },
                };
                let mut inner = quote! {
                    #discriminant_init
                    __h = __h.str(#v_str).u64(#v_idx_u64).bytes(&__v.to_le_bytes());
                    __next = __v.wrapping_add(1);
                };
                for (f_idx, field) in variant.fields.iter().enumerate() {
                    let f_str = field
                        .ident
                        .as_ref()
                        .map_or_else(|| f_idx.to_string(), |id| id.unraw().to_string());
                    let ty_str = canonical_token_string(&field.ty);
                    let f_idx_u64 = f_idx as u64;
                    inner = quote! {
                        #inner
                        __h = __h.field(#f_str, #ty_str, #f_idx_u64);
                    };
                }
                let variant_cfgs = cfg_predicates(&variant.attrs);
                let gate = if variant_cfgs.is_empty() {
                    quote!()
                } else {
                    quote! { #[cfg(all(#(#variant_cfgs),*))] }
                };
                steps.push(quote! {
                    #gate
                    {
                        #inner
                    }
                });
            }
        }
        Data::Union(u) => {
            for (f_idx, field) in u.fields.named.iter().enumerate() {
                let f_str = field
                    .ident
                    .as_ref()
                    .map_or_else(|| f_idx.to_string(), |id| id.unraw().to_string());
                let ty_str = canonical_token_string(&field.ty);
                let f_idx_u64 = f_idx as u64;
                steps.push(quote! {
                    __h = __h.field(#f_str, #ty_str, #f_idx_u64);
                });
            }
        }
    }

    let env_key = format!("DREAMVM_LAYOUT_{ident_str}");
    quote! {{
        let mut __h = #resources_ident::LayoutHasher::new(
            ::core::concat!(::core::module_path!(), "::", #ident_str),
        )
        .u64(::core::mem::size_of::<#ident>() as u64)
        .u64(::core::mem::align_of::<#ident>() as u64);
        #(#steps)*
        __h = __h.opt_str(::core::option_env!(#env_key));
        __h.finish()
    }}
}

/// Mark a concrete Rust type as a counted NIF resource (`dreamvm:resource_info`).
#[proc_macro_attribute]
pub fn resource(attr: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    let args = proc_macro2::TokenStream::from(attr);
    expand_resource(input, args, ExpansionTarget::Component, true)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[proc_macro_attribute]
pub fn native_resource(attr: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    let args = proc_macro2::TokenStream::from(attr);
    expand_resource(input, args, ExpansionTarget::NativeFacade, true)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive `NifResource` with deterministic compile-time `LAYOUT_HASH`
/// (`#[resource(name = "...")]` optional, `#[resource(on_owner_down = path)]`
/// optional).
#[proc_macro_derive(Resource, attributes(resource))]
pub fn derive_resource(item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    expand_derive_resource(input, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[proc_macro_derive(NativeResource, attributes(resource))]
pub fn derive_native_resource(item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    expand_derive_resource(input, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_derive_resource(
    input: DeriveInput,
    target: ExpansionTarget,
) -> syn::Result<proc_macro2::TokenStream> {
    let mut attr_tokens: Option<TokenStream2> = None;
    for attr in &input.attrs {
        if !attr.path().is_ident("resource") {
            continue;
        }
        if attr_tokens.is_some() {
            return Err(syn::Error::new_spanned(
                attr,
                "duplicate `#[resource(...)]`: a resource takes at most one helper attribute",
            ));
        }
        let syn::Meta::List(list) = &attr.meta else {
            return Err(syn::Error::new_spanned(
                attr,
                "expected `#[resource(name = \"...\")]` or `#[resource(on_owner_down = path)]`",
            ));
        };
        attr_tokens = Some(list.tokens.clone());
    }
    expand_resource(input, attr_tokens.unwrap_or_default(), target, false)
}

/// Derive compile-time `SERVICE_LAYOUT_HASH` and `dreamvm dev` hot-reload metadata for a
/// stateful `TypedGenServer` service (`#[reload_service(name = "...", migrate = true)]`).
#[proc_macro_derive(Service, attributes(reload_service))]
pub fn derive_service(item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    expand_service(input, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[proc_macro_derive(NativeService, attributes(reload_service))]
pub fn derive_native_service(item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    expand_service(input, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_service(
    input: DeriveInput,
    target: ExpansionTarget,
) -> syn::Result<proc_macro2::TokenStream> {
    let ident = &input.ident;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(
            input.generics.span(),
            "#[derive(ReloadableService)] does not support generic service state types",
        ));
    }
    let mut svc_name: Option<String> = None;
    let mut migrate: Option<bool> = None;
    for attr in &input.attrs {
        if !attr.path().is_ident("reload_service") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("name") {
                if svc_name.is_some() {
                    return Err(meta.error("duplicate `name` option"));
                }
                svc_name = Some(meta.value()?.parse::<syn::LitStr>()?.value());
                Ok(())
            } else if meta.path.is_ident("migrate") {
                if migrate.is_some() {
                    return Err(meta.error("duplicate `migrate` option"));
                }
                migrate = Some(meta.value()?.parse::<syn::LitBool>()?.value);
                Ok(())
            } else {
                Err(meta.error(
                    "unknown #[reload_service(...)] option; expected `name = \"...\"` or `migrate = true|false`",
                ))
            }
        })?;
    }
    let migrate = migrate.unwrap_or(false);
    let service_name = svc_name.unwrap_or_else(|| inferred_wire_name(ident));
    let resources_path = sdk_component_path(SdkComponent::Resources, target);
    let res_alias = format_ident!("dreamvm_resources");
    let layout_expr = compute_layout_hash_expr(&input, &res_alias);

    Ok(quote! {
        impl #ident {
            /// Deterministic 64-bit compile-time memory layout hash (`ADR 0066`).
            #[doc(hidden)]
            pub const SERVICE_LAYOUT_HASH: u64 = {
                #[allow(unused_imports)]
                use #resources_path as dreamvm_resources;
                #layout_expr
            };
        }

        #[allow(unexpected_cfgs)]
        const _: () = {
            #[allow(unused_imports)]
            use #resources_path as dreamvm_resources;

            dreamvm_resources::inventory::submit! {
                dreamvm_resources::DevServiceLayoutInfo {
                    service_name: #service_name,
                    rust_type: ::core::any::type_name::<#ident>,
                    layout_hash: <#ident>::SERVICE_LAYOUT_HASH,
                    supports_state_migration: #migrate,
                }
            }

            #[cfg(dreamvm_dev_reload)]
            const __DREAMVM_DEV_SERVICE_STAMP: (&str, u64, bool) = (
                #service_name,
                <#ident>::SERVICE_LAYOUT_HASH,
                #migrate,
            );
        };
    })
}

fn expand_resource(
    input: DeriveInput,
    args: proc_macro2::TokenStream,
    target: ExpansionTarget,
    emit_input: bool,
) -> syn::Result<proc_macro2::TokenStream> {
    let ident = &input.ident;

    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(
            input.generics.span(),
            "#[resource] does not support generic types; wrap the concrete state",
        ));
    }

    let mut name: Option<String> = None;
    let mut on_owner_down: Option<syn::ExprPath> = None;
    if !args.is_empty() {
        let parser = syn::meta::parser(|meta| {
            if meta.path.is_ident("name") {
                if name.is_some() {
                    return Err(meta.error("duplicate `name` option"));
                }
                let lit = meta.value()?.parse::<syn::LitStr>()?;
                let parsed_name = lit.value();
                check_atom_length(&parsed_name, &lit)?;
                name = Some(parsed_name);
                Ok(())
            } else if meta.path.is_ident("on_owner_down") {
                if on_owner_down.is_some() {
                    return Err(meta.error("duplicate `on_owner_down` option"));
                }
                on_owner_down = Some(meta.value()?.parse::<syn::ExprPath>()?);
                Ok(())
            } else {
                Err(meta.error(
                    "unknown #[resource(...)] option; expected `name = \"...\"` or `on_owner_down = path`",
                ))
            }
        });
        syn::parse::Parser::parse2(parser, args)?;
    }
    let name = name.unwrap_or_else(|| inferred_wire_name(ident));
    let resources_path = sdk_component_path(SdkComponent::Resources, target);
    let dev_reload_path = dev_reload_crate_path(target);
    let res_alias = format_ident!("dreamvm_resources");
    let layout_expr = compute_layout_hash_expr(&input, &res_alias);
    let item_out = if emit_input { quote!(#input) } else { quote!() };

    let dev_reborrow_method = if let Some(ref dr_path) = dev_reload_path {
        quote! {
            #[cfg(dreamvm_dev_reload)]
            fn dev_reborrow_verified<'__a>(
                __any: &'__a (dyn ::core::any::Any + ::core::marker::Send + ::core::marker::Sync),
                __stored: &dreamvm_resources::ResourceLayoutMeta,
            ) -> ::core::option::Option<&'__a Self> {
                let __exp = dreamvm_resources::ResourceLayoutMeta::with_shape(
                    #name,
                    <Self as dreamvm_resources::NifResource>::LAYOUT_HASH,
                    __stored.dylib_gen.max(1),
                    ::core::mem::size_of::<Self>(),
                    ::core::mem::align_of::<Self>(),
                );
                #dr_path::borrow_verified_dev_resource::<Self>(__any, __stored, &__exp)
            }
        }
    } else {
        quote!()
    };

    let install_reborrower_expr = if let Some(ref dr_path) = dev_reload_path {
        quote! {{
            #[cfg(dreamvm_dev_reload)]
            let __hook: ::core::option::Option<fn()> = ::core::option::Option::Some(|| {
                dreamvm_resources::register_dev_inner_reborrower::<#ident>(|__any, __stored| {
                    let __exp = dreamvm_resources::ResourceLayoutMeta::with_shape(
                        #name,
                        <#ident as dreamvm_resources::NifResource>::LAYOUT_HASH,
                        __stored.dylib_gen.max(1),
                        ::core::mem::size_of::<dreamvm_resources::CoreResourceInner<#ident>>(),
                        ::core::mem::align_of::<dreamvm_resources::CoreResourceInner<#ident>>(),
                    );
                    #dr_path::borrow_verified_dev_resource::<
                        dreamvm_resources::CoreResourceInner<#ident>,
                    >(__any, __stored, &__exp)
                });
            });
            #[cfg(not(dreamvm_dev_reload))]
            let __hook: ::core::option::Option<fn()> = ::core::option::Option::None;
            __hook
        }}
    } else {
        quote!(::core::option::Option::None)
    };

    let (has_owner_down_const, auto_hook_fn, owner_down_impl) = match on_owner_down {
        Some(hook_path) => (
            quote!(
                const HAS_OWNER_DOWN: bool = true;
            ),
            quote! {
                fn invoke_auto_owner_down(
                    &self,
                    __ctx: &mut dreamvm_resources::OwnerDownCtx<'_>,
                    __owner: dreamvm_resources::ErlyPid,
                ) {
                    dreamvm_resources::dispatch_owner_down_hook(#hook_path, self, __ctx, __owner);
                }
            },
            quote! {
                impl dreamvm_resources::CoreOnOwnerDown for #ident {
                    fn on_owner_down(&self, __owner: dreamvm_resources::ErlyPid) {
                        let mut __ctx = dreamvm_resources::OwnerDownCtx::new(
                            ::core::clone::Clone::clone(&__owner),
                            dreamvm_resources::ExitReasonView::new(::core::option::Option::None),
                        );
                        dreamvm_resources::dispatch_owner_down_hook(#hook_path, self, &mut __ctx, __owner);
                    }

                    fn on_owner_down_with_ctx(
                        &self,
                        __ctx: &mut dreamvm_resources::OwnerDownCtx<'_>,
                        __owner: dreamvm_resources::ErlyPid,
                    ) {
                        dreamvm_resources::dispatch_owner_down_hook(#hook_path, self, __ctx, __owner);
                    }
                }
            },
        ),
        None => (quote!(), quote!(), quote!()),
    };

    Ok(quote! {
        #item_out

        #[allow(unexpected_cfgs)]
        const _: () = {
            #[allow(unused_imports)]
            use #resources_path as dreamvm_resources;

            impl dreamvm_resources::NifResource for #ident {
                const RESOURCE_NAME: &'static str = #name;
                const LAYOUT_HASH: u64 = #layout_expr;
                #has_owner_down_const
                fn live_count() -> &'static ::std::sync::atomic::AtomicUsize {
                    static COUNT: ::std::sync::atomic::AtomicUsize =
                        ::std::sync::atomic::AtomicUsize::new(0);
                    &COUNT
                }
                fn leaked_destructors() -> &'static ::std::sync::atomic::AtomicUsize {
                    static LEAKED: ::std::sync::atomic::AtomicUsize =
                        ::std::sync::atomic::AtomicUsize::new(0);
                    &LEAKED
                }
                #auto_hook_fn
                #dev_reborrow_method
            }

            #owner_down_impl

            dreamvm_resources::inventory::submit! {
                dreamvm_resources::ResourceTypeInfo {
                    name: #name,
                    live: || dreamvm_resources::load_count(
                        <#ident as dreamvm_resources::NifResource>::live_count(),
                    ),
                }
            }

            dreamvm_resources::inventory::submit! {
                dreamvm_resources::ResourceLeakedInfo {
                    name: #name,
                    leaked: || dreamvm_resources::load_count(
                        <#ident as dreamvm_resources::NifResource>::leaked_destructors(),
                    ),
                }
            }

            dreamvm_resources::inventory::submit! {
                dreamvm_resources::DevResourceLayoutInfo {
                    rust_type: ::core::any::type_name::<#ident>,
                    label: #name,
                    layout_hash: <#ident as dreamvm_resources::NifResource>::LAYOUT_HASH,
                    size: ::core::mem::size_of::<dreamvm_resources::CoreResourceInner<#ident>>(),
                    align: ::core::mem::align_of::<dreamvm_resources::CoreResourceInner<#ident>>(),
                    live: || dreamvm_resources::load_count(
                        <#ident as dreamvm_resources::NifResource>::live_count(),
                    ),
                    install_reborrower: #install_reborrower_expr,
                }
            }

            #[cfg(dreamvm_dev_reload)]
            const __DREAMVM_DEV_RESOURCE_STAMP: (&str, u64) = (
                #name,
                <#ident as dreamvm_resources::NifResource>::LAYOUT_HASH,
            );
        };
    })
}

// ===========================================================================
// #[beam_module("Elixir.Mod")] + #[import] / #[import(process)]
// ===========================================================================

struct BeamModuleName(LitStr);

impl syn::parse::Parse for BeamModuleName {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        let key = if input.peek(LitStr) {
            "module".to_owned()
        } else {
            let key: Ident = input.parse()?;
            if input.peek(Token![:]) {
                input.parse::<Token![:]>()?;
            } else {
                input.parse::<Token![=]>()?;
            }
            key.to_string()
        };
        let lit: LitStr = input.parse()?;
        let _: Option<Token![,]> = input.parse()?;
        let name = lit.value();
        let unprefixed_alias =
            name.starts_with(|c: char| c.is_ascii_uppercase()) && !name.starts_with("Elixir.");
        let message = match key.as_str() {
            "elixir" if unprefixed_alias => {
                return Ok(Self(LitStr::new(&format!("Elixir.{name}"), lit.span())));
            }
            "elixir" => "use an Elixir alias such as `elixir = \"MyApp.Native\"`".to_owned(),
            "module" if unprefixed_alias => format!(
                "did you mean \"Elixir.{name}\" or `elixir = \"{name}\"`? Use `raw_module` for an exact atom spelling."
            ),
            "module" | "raw_module" => return Ok(Self(lit)),
            _ => "expected `module`, `elixir`, or `raw_module`".to_owned(),
        };
        Err(syn::Error::new_spanned(lit, message))
    }
}

struct BeamModule {
    attrs: Vec<syn::Attribute>,
    vis: Visibility,
    name: Ident,
    fns: Vec<ForeignItemFn>,
}

impl syn::parse::Parse for BeamModule {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        let attrs = input.call(syn::Attribute::parse_outer)?;
        let vis: Visibility = input.parse()?;
        input.parse::<Token![mod]>()?;
        let name: Ident = input.parse()?;
        let content;
        syn::braced!(content in input);
        let mut fns = Vec::new();
        while !content.is_empty() {
            let ahead = content.fork();
            let _ = ahead.call(syn::Attribute::parse_outer);
            let _ = ahead.parse::<Visibility>();
            if !ahead.peek(Token![fn])
                && !ahead.peek(Token![async])
                && let Ok(item) = content.parse::<syn::Item>()
            {
                return Err(syn::Error::new_spanned(
                    item,
                    "`#[beam_module]` blocks may only contain `#[import] fn ...;` declarations; move shared types, constants, and `use` items to the enclosing module (they are in scope automatically via `use super::*;`)",
                ));
            }
            let attrs = content.call(syn::Attribute::parse_outer)?;
            let vis: Visibility = content.parse()?;
            let sig: syn::Signature = content.parse()?;
            if content.peek(syn::token::Brace) {
                return Err(syn::Error::new_spanned(
                    &sig.ident,
                    "`#[beam_module]` imports are body-less declarations (`#[import] fn name(...) -> Ret;`); remove the function body",
                ));
            }
            let semi_token: Token![;] = content.parse()?;
            fns.push(ForeignItemFn {
                attrs,
                vis,
                sig,
                semi_token,
            });
        }
        Ok(BeamModule {
            attrs,
            vis,
            name,
            fns,
        })
    }
}

fn validate_module_string(lit: &LitStr) -> syn::Result<()> {
    check_atom_length(&lit.value(), lit)?;
    if is_valid_module(&lit.value()) {
        Ok(())
    } else {
        Err(syn::Error::new_spanned(
            lit,
            format!(
                "invalid BEAM module name {:?}: expected an Elixir module \
                 (`Elixir.Foo.Bar`) or a lowercase Erlang atom (`my_mod`)",
                lit.value()
            ),
        ))
    }
}

fn is_valid_module(s: &str) -> bool {
    if s.is_empty() || s.contains(char::is_whitespace) {
        return false;
    }
    if let Some(rest) = s.strip_prefix("Elixir.") {
        if rest.is_empty() {
            return false;
        }
        return rest.split('.').all(|seg| {
            let mut cs = seg.chars();
            matches!(cs.next(), Some(c) if c.is_ascii_uppercase())
                && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
    }
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_lowercase())
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@')
}

#[derive(Default)]
struct ImportOptions {
    process: bool,
    bare: bool,
    name: Option<LitStr>,
}

fn import_options(f: &ForeignItemFn) -> syn::Result<ImportOptions> {
    let mut imports = f.attrs.iter().filter(|attr| attr.path().is_ident("import"));
    let attr = imports.next().ok_or_else(|| {
        syn::Error::new_spanned(
            &f.sig.ident,
            "every function inside `#[beam_module]` must carry `#[import]` or `#[import(process)]`",
        )
    })?;
    if let Some(duplicate) = imports.next() {
        return Err(syn::Error::new_spanned(
            duplicate,
            "duplicate `#[import]` attribute on one function",
        ));
    }
    let mut options = ImportOptions::default();
    if !matches!(attr.meta, syn::Meta::Path(_)) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("process") && !options.process {
                options.process = true;
            } else if meta.path.is_ident("bare") && !options.bare {
                options.bare = true;
            } else if meta.path.is_ident("name") && options.name.is_none() {
                let name: LitStr = meta.value()?.parse()?;
                check_atom_length(&name.value(), &name)?;
                options.name = Some(name);
            } else if meta.path.is_ident("inline") {
                return Err(meta.error("inline imports are unavailable; use #[import(process)] with an exclusive process context, or #[import] for isolated evaluation"));
            } else {
                return Err(meta.error("expected one of `process`, `bare`, or `name = \"...\"` (each at most once)"));
            }
            Ok(())
        })?;
    }
    Ok(options)
}

fn check_import_signature(f: &ForeignItemFn) -> syn::Result<()> {
    let sig = &f.sig;
    if let Some(a) = &sig.asyncness {
        return Err(syn::Error::new_spanned(
            a,
            "import declarations cannot be `async`: declare the BEAM success \
             type normally; the generated function is already asynchronous",
        ));
    }
    if let Some(rcv) = sig.receiver() {
        return Err(syn::Error::new_spanned(
            rcv,
            "imported functions cannot take `self`: a BEAM import is a free \
             MFA, not a method. Declare it as a free function.",
        ));
    }
    if sig.inputs.len() > 255 {
        return Err(syn::Error::new_spanned(
            &sig.inputs,
            "BEAM import arity must be in 0..=255",
        ));
    }
    if !sig.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &sig.generics,
            "imported functions cannot be generic: the MFA arity must be known \
             at registration time.",
        ));
    }
    Ok(())
}

fn reject_ambiguous_byte_list(ty: &Type, boundary: &str, direction: &str) -> syn::Result<()> {
    if contains_vec_u8(ty) {
        return Err(syn::Error::new_spanned(
            ty,
            format!(
                "a {boundary} containing `Vec<u8>` is ambiguous: it {direction} a BEAM list, not a binary; use `ByteList` for an intentional byte list or `Bytes` for binary data"
            ),
        ));
    }
    Ok(())
}

struct ImportReturnShape {
    value: TokenStream2,
    error: TokenStream2,
    decoder: TokenStream2,
    bare: bool,
}

impl ImportReturnShape {
    fn wrapper_result_ty(&self) -> TokenStream2 {
        let Self { value, error, .. } = self;
        quote!(::core::result::Result<#value, dreamvm_nif::ImportError<#error>>)
    }

    fn decode_expr(&self) -> TokenStream2 {
        let decoder = &self.decoder;
        quote!(#decoder(__reply))
    }

    fn map_err_expr(&self, expr: TokenStream2) -> TokenStream2 {
        if self.bare {
            expr
        } else {
            quote!((#expr).map_err(dreamvm_nif::ImportError::into_domain))
        }
    }
}

fn import_return_shape(ret: &ReturnType, bare: bool) -> syn::Result<ImportReturnShape> {
    let ty = match ret {
        ReturnType::Default => quote!(()),
        ReturnType::Type(_, ty) => {
            reject_ambiguous_byte_list(ty, "typed import return", "decodes")?;
            quote!(#ty)
        }
    };
    if bare {
        Ok(ImportReturnShape {
            decoder: quote!(dreamvm_nif::imports::decode_import_reply::<#ty>),
            value: ty,
            error: quote!(::core::convert::Infallible),
            bare,
        })
    } else {
        let policy = quote!(<#ty as dreamvm_nif::imports::ImportResultPolicy>);
        Ok(ImportReturnShape {
            value: quote!(#policy::Value),
            error: quote!(#policy::Error),
            decoder: quote!(#policy::decode_reply),
            bare,
        })
    }
}

/// Generate typed Rust calls for a BEAM module, using a module atom or an
/// Elixir alias such as `elixir = "MyApp.Native"`.
#[proc_macro_attribute]
pub fn beam_module(attr: TokenStream, item: TokenStream) -> TokenStream {
    let BeamModuleName(lit) = parse_macro_input!(attr as BeamModuleName);
    let module = parse_macro_input!(item as BeamModule);
    expand_beam_module(lit, module, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[proc_macro_attribute]
pub fn native_beam_module(attr: TokenStream, item: TokenStream) -> TokenStream {
    let BeamModuleName(lit) = parse_macro_input!(attr as BeamModuleName);
    let module = parse_macro_input!(item as BeamModule);
    expand_beam_module(lit, module, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Retires every argument before the call can suspend, on the success and the
/// early-error paths alike. Each one is retired even if an earlier argument's
/// `Drop` panics; the first panic is re-raised afterwards, so a second one
/// cannot abort the process mid-unwind.
fn retire_import_arguments(
    arg_values: impl Iterator<Item = TokenStream2>,
) -> proc_macro2::TokenStream {
    let steps = arg_values.map(
        |value| quote!(dreamvm_nif::imports::retire_import_argument(#value, &mut __retire_panic);),
    );
    quote! {
        let mut __retire_panic = ::core::option::Option::None;
        #(#steps)*
        dreamvm_nif::imports::finish_import_retirement(__retire_panic);
    }
}

struct SubmoduleImportCtx<'a> {
    fn_vis: &'a Visibility,
    fn_cfgs: &'a [&'a syn::Attribute],
    fn_attrs: &'a [&'a syn::Attribute],
    fn_name: &'a Ident,
    reg_path: &'a TokenStream2,
    arity_usize: usize,
    arg_decls: &'a [TokenStream2],
    push_steps: &'a [TokenStream2],
    drop_steps: &'a TokenStream2,
    ret_shape: &'a ImportReturnShape,
}

fn build_eval_submodule_items(
    ctx: &SubmoduleImportCtx<'_>,
    blocking_fn_name: &Ident,
) -> TokenStream2 {
    let SubmoduleImportCtx {
        fn_vis,
        fn_cfgs,
        fn_attrs,
        fn_name,
        reg_path,
        arity_usize,
        arg_decls,
        push_steps,
        drop_steps,
        ret_shape,
    } = ctx;
    let wrapper_ret = ret_shape.wrapper_result_ty();
    let decode_expr = ret_shape.decode_expr();
    let pack_expr = quote! {
        (|| -> ::core::result::Result<dreamvm_nif::imports::ImportArgPack, dreamvm_nif::ImportError> {
            #[allow(unused_mut)]
            let mut __pack = dreamvm_nif::imports::ImportArgumentEncoder::begin_import_args(&*host, #arity_usize)?;
            #(#push_steps)*
            __pack.finish()
        })()
    };
    let mapped_args = ret_shape.map_err_expr(quote!(__args));
    let mapped_async_call = ret_shape.map_err_expr(quote! {
        dreamvm_nif::imports::AsyncImportHost::invoke_import_async(
            host,
            #reg_path,
            __args,
            __timeout,
        ).await
    });
    let mapped_blocking_call = ret_shape.map_err_expr(quote! {
        dreamvm_nif::imports::BlockingImportHost::invoke_import_blocking(
            host,
            #reg_path,
            __args,
            __timeout,
        )
    });
    let blocking_arg_decls = arg_decls.to_vec();

    quote! {
        #(#fn_cfgs)*
        #(#fn_attrs)*
        #[doc = ""]
        #[doc = "Evaluate on a crash-isolated BEAM helper process (`Node`). Borrowed arguments encode synchronously before awaiting."]
        #fn_vis fn #fn_name<'__host, __H: dreamvm_nif::imports::AsyncImportHost + ::core::marker::Sync>(
            host: &'__host __H,
            #(#arg_decls,)*
            __timeout: ::core::time::Duration,
        ) -> impl ::core::future::Future<Output = #wrapper_ret> + Send + '__host + use<'__host, __H> {
            let __args = #pack_expr;
            #drop_steps
            async move {
                let __args = #mapped_args?;
                let __reply = #mapped_async_call?;
                #decode_expr
            }
        }

        #(#fn_cfgs)*
        #(#fn_attrs)*
        #[doc = concat!("Call [`", stringify!(#fn_name), "`] synchronously on an isolated BEAM process from a blocking OS thread.")]
        #fn_vis fn #blocking_fn_name<__H: dreamvm_nif::imports::BlockingImportHost>(
            host: &__H,
            #(#blocking_arg_decls,)*
            __timeout: ::core::time::Duration,
        ) -> #wrapper_ret {
            let __args = #pack_expr;
            #drop_steps
            let __args = #mapped_args?;
            let __reply = #mapped_blocking_call?;
            #decode_expr
        }
    }
}

fn build_apply_submodule_items(
    ctx: &SubmoduleImportCtx<'_>,
    blocking_fn_name: &Ident,
    prepare_fn_name: &Ident,
) -> TokenStream2 {
    let SubmoduleImportCtx {
        fn_vis,
        fn_cfgs,
        fn_attrs,
        fn_name,
        reg_path,
        arity_usize,
        arg_decls,
        push_steps,
        drop_steps,
        ret_shape,
    } = ctx;
    let wrapper_ret = ret_shape.wrapper_result_ty();
    let ImportReturnShape {
        value,
        error,
        decoder,
        ..
    } = ret_shape;
    let decode_expr = ret_shape.decode_expr();
    let pack_expr = quote! {
        (|| -> ::core::result::Result<dreamvm_nif::imports::ImportArgPack, dreamvm_nif::ImportError> {
            dreamvm_nif::imports::PrepareProcessImportHost::check_process_import_available(&*host)?;
            #[allow(unused_mut)]
            let mut __pack = dreamvm_nif::imports::ImportArgumentEncoder::begin_import_args(&*host, #arity_usize)?;
            #(#push_steps)*
            __pack.finish()
        })()
    };
    let mapped_args = ret_shape.map_err_expr(quote!(__args));
    let mapped_async_call = ret_shape.map_err_expr(quote! {
        dreamvm_nif::imports::AsyncProcessImportHost::invoke_process_import(
            host,
            #reg_path,
            __args,
        ).await
    });
    let mapped_blocking_call = ret_shape.map_err_expr(quote! {
        dreamvm_nif::imports::BlockingProcessImportHost::invoke_process_import(
            host,
            #reg_path,
            __args,
        )
    });
    let blocking_decls = arg_decls.to_vec();
    let prepare_decls = arg_decls.to_vec();

    quote! {
        #(#fn_cfgs)*
        #(#fn_attrs)*
        #[doc = "Prepare this typed same-PID call during a serialized callback without retaining any callback borrow."]
        #fn_vis fn #prepare_fn_name<__H: dreamvm_nif::imports::PrepareProcessImportHost>(
            host: &mut __H,
            #(#prepare_decls),*
        ) -> ::core::result::Result<dreamvm_nif::imports::ProcessImport<#value, #error>, dreamvm_nif::ImportError<#error>> {
            let __args = #pack_expr;
            #drop_steps
            let __args = #mapped_args?;
            ::core::result::Result::Ok(dreamvm_nif::imports::ProcessImport::new(#reg_path, __args, #decoder))
        }

        #(#fn_cfgs)*
        #(#fn_attrs)*
        #[doc = "Run under the caller's own PID (`AsyncCtx`, `CallbackCtx`, or `SerializedServiceContext`). Arguments encode and drop before awaiting."]
        #fn_vis fn #fn_name<'__process, __H: dreamvm_nif::imports::AsyncProcessImportHost>(
            host: &'__process mut __H,
            #(#arg_decls),*
        ) -> impl ::core::future::Future<Output = #wrapper_ret> + Send + '__process + use<'__process, __H> {
            let __args = #pack_expr;
            #drop_steps
            async move {
                let __args = #mapped_args?;
                let __reply = #mapped_async_call?;
                #decode_expr
            }
        }

        #(#fn_cfgs)*
        #(#fn_attrs)*
        #[doc = "Run under the caller's own PID on a blocking OS-thread process home (`ThreadCtx`)."]
        #fn_vis fn #blocking_fn_name<__H: dreamvm_nif::imports::BlockingProcessImportHost>(
            host: &mut __H,
            #(#blocking_decls),*
        ) -> #wrapper_ret {
            let __args = #pack_expr;
            #drop_steps
            let __args = #mapped_args?;
            let __reply = #mapped_blocking_call?;
            #decode_expr
        }
    }
}

fn build_fiber_submodule_items(
    ctx: &SubmoduleImportCtx<'_>,
    isolated_fn_name: &Ident,
) -> TokenStream2 {
    let SubmoduleImportCtx {
        fn_vis,
        fn_cfgs,
        fn_attrs,
        fn_name,
        reg_path,
        arity_usize,
        arg_decls,
        push_steps,
        drop_steps,
        ret_shape,
    } = ctx;
    let wrapper_ret = ret_shape.wrapper_result_ty();
    let decode_expr = ret_shape.decode_expr();
    let same_pid_pack = quote! {
        (|| -> ::core::result::Result<dreamvm_nif::imports::ImportArgPack, dreamvm_nif::ImportError> {
            dreamvm_nif::imports::PrepareProcessImportHost::check_process_import_available(&*host)?;
            #[allow(unused_mut)]
            let mut __pack = dreamvm_nif::imports::ImportArgumentEncoder::begin_import_args(&*host, #arity_usize)?;
            #(#push_steps)*
            __pack.finish()
        })()
    };
    let isolated_pack = quote! {
        (|| -> ::core::result::Result<dreamvm_nif::imports::ImportArgPack, dreamvm_nif::ImportError> {
            #[allow(unused_mut)]
            let mut __pack = dreamvm_nif::imports::ImportArgumentEncoder::begin_import_args(&*host, #arity_usize)?;
            #(#push_steps)*
            __pack.finish()
        })()
    };
    let mapped_args = ret_shape.map_err_expr(quote!(__args));
    let mapped_same_pid = ret_shape.map_err_expr(quote! {
        dreamvm_nif::imports::FiberProcessImportHost::invoke_process_import(
            host,
            #reg_path,
            __args,
        )
    });
    let mapped_isolated = ret_shape.map_err_expr(quote! {
        dreamvm_nif::imports::FiberImportHost::invoke_import_fiber(
            host,
            #reg_path,
            __args,
            __timeout,
        )
    });
    let isolated_decls = arg_decls.to_vec();

    quote! {
        #(#fn_cfgs)*
        #(#fn_attrs)*
        #[doc = "Run under the cooperative [`Fiber`]'s own PID (`self()`, mailbox, and process dictionary preserved)."]
        #fn_vis fn #fn_name<__H: dreamvm_nif::imports::FiberProcessImportHost>(
            host: &mut __H,
            #(#arg_decls),*
        ) -> #wrapper_ret {
            let __args = #same_pid_pack;
            #drop_steps
            let __args = #mapped_args?;
            let __reply = #mapped_same_pid?;
            #decode_expr
        }

        #(#fn_cfgs)*
        #(#fn_attrs)*
        #[doc = concat!("Evaluate [`", stringify!(#fn_name), "`] from a fiber on a crash-isolated BEAM helper process with `timeout`.")]
        #fn_vis fn #isolated_fn_name<__H: dreamvm_nif::imports::FiberImportHost>(
            host: &mut __H,
            #(#isolated_decls,)*
            __timeout: ::core::time::Duration,
        ) -> #wrapper_ret {
            let __args = #isolated_pack;
            #drop_steps
            let __args = #mapped_args?;
            let __reply = #mapped_isolated?;
            #decode_expr
        }
    }
}

/// True for plain `#[cfg(...)]` attributes, which gate every generated item
/// for the declaration.
fn is_gate_attr(attr: &syn::Attribute) -> bool {
    attr.path().is_ident("cfg")
}

/// The presence predicates a single `#[cfg_attr(pred, ...)]` contributes:
/// each nested `cfg(inner)` item contributes `any(not(pred), inner)` because
/// the nested attribute applies only when `pred` holds and the declaration
/// stays enabled whenever it does not; each nested `#[cfg_attr(...)]` item
/// recurses the same way. The body is split on top-level commas at the token
/// level, so edition-2024 boolean guards (`true`, `false`) parse too.
fn cfg_attr_presence_predicates(attr: &syn::Attribute) -> Vec<TokenStream2> {
    let syn::Meta::List(body) = &attr.meta else {
        return Vec::new();
    };
    let slices = split_top_level_commas(body.tokens.clone());
    let Some(guard) = slices.first() else {
        return Vec::new();
    };
    nested_presence_predicates(&quote!(#guard), slices[1..].iter().cloned())
}

/// Splits a token stream on its top-level `,` separators. Token trees are
/// atomic, so commas inside `(...)` groups never surface here; this is what
/// lets `cfg_attr` bodies carry edition-2024 boolean predicates (`true`,
/// `false`), which `syn::Meta` rejects.
fn split_top_level_commas(tokens: TokenStream2) -> Vec<TokenStream2> {
    let mut slices = Vec::new();
    let mut current = TokenStream2::new();
    for token in tokens {
        match token {
            TokenTree::Punct(ref punct) if punct.as_char() == ',' => {
                slices.push(std::mem::take(&mut current));
            }
            token => current.extend([token]),
        }
    }
    if !current.is_empty() {
        slices.push(current);
    }
    slices
}

/// The presence predicates of a `cfg_attr` body under one already-resolved
/// `guard` token slice. A slice spelled `cfg(<predicate>)` contributes
/// `any(not(<guard>), <predicate>)`; a slice spelled `cfg_attr(...)` recurses
/// the same way, because a nested attribute applies only when the guard
/// holds and the declaration stays enabled whenever it does not. Anything
/// else (a `deprecated`, `allow`, ...) is callable-facing and contributes no
/// presence predicate.
fn nested_presence_predicates(
    guard: &TokenStream2,
    items: impl Iterator<Item = TokenStream2>,
) -> Vec<TokenStream2> {
    let mut out = Vec::new();
    for item in items {
        let mut tokens = item.into_iter();
        let Some(TokenTree::Ident(lead)) = tokens.next() else {
            continue;
        };
        let Some(TokenTree::Group(group)) = tokens.next() else {
            continue;
        };
        if group.delimiter() != proc_macro2::Delimiter::Parenthesis {
            continue;
        }
        if lead == "cfg" {
            let inner = group.stream();
            out.push(quote!(any(not(#guard), #inner)));
        } else if lead == "cfg_attr" {
            let nested = split_top_level_commas(group.stream());
            let Some(nested_guard) = nested.first() else {
                continue;
            };
            for predicate in
                nested_presence_predicates(&quote!(#nested_guard), nested[1..].iter().cloned())
            {
                out.push(quote!(any(not(#guard), #predicate)));
            }
        }
    }
    out
}

/// Every presence predicate of a declaration. Plain `#[cfg(...)]`
/// contributes its argument directly; a `#[cfg_attr(pred, cfg(inner), ...)]`
/// contributes `any(not(pred), inner)` per nested `cfg` item.
fn cfg_predicates(attrs: &[syn::Attribute]) -> Vec<TokenStream2> {
    let mut out = Vec::new();
    for attr in attrs {
        let Some(ident) = attr.path().get_ident() else {
            continue;
        };
        match ident.to_string().as_str() {
            "cfg" => match &attr.meta {
                syn::Meta::List(list) => out.push(list.tokens.clone()),
                syn::Meta::Path(path) => out.push(quote!(#path)),
                syn::Meta::NameValue(nv) => out.push(quote!(#nv)),
            },
            "cfg_attr" => out.extend(cfg_attr_presence_predicates(attr)),
            _ => {}
        }
    }
    out
}

/// Defers one collision between two declarations to compile time, so
/// mutually exclusive `#[cfg]` branches compile while both-active builds
/// still fail with the collision diagnostic.
fn deferred_collision_check(
    lhs: &[TokenStream2],
    rhs: &[TokenStream2],
    message: &str,
) -> TokenStream2 {
    let predicates = lhs.iter().chain(rhs);
    quote! {
        #[allow(unexpected_cfgs)]
        const _: () = {
            #[cfg(all(#(#predicates),*))]
            ::core::compile_error!(#message);
        };
    }
}

/// Translates a declaration visibility for emission one module deeper, so a
/// route reaches exactly what the top-level wrapper reaches. Relative paths
/// rebase one module outward; `pub`, `pub(crate)`, and `pub(in crate::...)`
/// are already depth-independent and stay as authored.
fn rebase_route_visibility(vis: &Visibility) -> Visibility {
    match vis {
        Visibility::Public(_) => syn::parse_quote!(pub),
        Visibility::Inherited => syn::parse_quote!(pub(super)),
        Visibility::Restricted(restricted) if restricted.in_token.is_none() => {
            match restricted
                .path
                .segments
                .first()
                .map(|segment| segment.ident.to_string())
                .as_deref()
            {
                Some("self") => syn::parse_quote!(pub(super)),
                Some("super") => syn::parse_quote!(pub(in super::super)),
                _ => Visibility::Restricted(restricted.clone()),
            }
        }
        Visibility::Restricted(restricted) => {
            let mut path = restricted.path.clone();
            let leading = path
                .segments
                .first()
                .map(|segment| segment.ident.to_string());
            match leading.as_deref() {
                Some("self") => {
                    let span = path.segments[0].ident.span();
                    path.segments[0].ident = Ident::new("super", span);
                }
                Some("super") => {
                    let span = path.segments[0].ident.span();
                    path.segments.insert(
                        0,
                        syn::PathSegment {
                            ident: Ident::new("super", span),
                            arguments: syn::PathArguments::None,
                        },
                    );
                }
                _ => {}
            }
            syn::parse_quote!(pub(in #path))
        }
    }
}

fn expand_beam_module(
    lit: LitStr,
    module: BeamModule,
    target: ExpansionTarget,
) -> syn::Result<TokenStream2> {
    validate_module_string(&lit)?;
    let nif_path = sdk_component_path(SdkComponent::Nif, target);
    let module_str = lit.value();
    let mod_attrs = &module.attrs;
    let mod_name = &module.name;
    let mod_vis = &module.vis;
    let mut declared_targets: std::collections::HashMap<(String, usize), Vec<usize>> =
        std::collections::HashMap::new();
    let mut deferred_collisions = Vec::new();
    let options = module
        .fns
        .iter()
        .map(import_options)
        .collect::<syn::Result<Vec<_>>>()?;
    let wire_names: Vec<_> = module
        .fns
        .iter()
        .zip(&options)
        .map(|(f, options)| {
            options
                .name
                .as_ref()
                .map_or_else(|| inferred_wire_name(&f.sig.ident), LitStr::value)
        })
        .collect();
    for (idx, (function, wire_name)) in module.fns.iter().zip(&wire_names).enumerate() {
        check_atom_length(wire_name, &function.sig.ident)?;
        let arity = function.sig.inputs.len();
        let target = (wire_name.clone(), arity);
        // A target shared by more than two declarations must fail whenever
        // any active pair exists, so check every prior declaration, not just
        // the immediately preceding one.
        for first in declared_targets.entry(target).or_default() {
            let message = format!(
                "more than one import resolves to the BEAM function `{wire_name}/{arity}`; \
                 rename one Rust declaration so each import has a distinct target"
            );
            let lhs = cfg_predicates(&module.fns[*first].attrs);
            let rhs = cfg_predicates(&function.attrs);
            if lhs.is_empty() && rhs.is_empty() {
                return Err(syn::Error::new_spanned(&function.sig.ident, message));
            }
            deferred_collisions.push(deferred_collision_check(&lhs, &rhs, &message));
        }
        declared_targets
            .entry((wire_name.clone(), arity))
            .or_default()
            .push(idx);
    }

    let declared_name_indices: std::collections::HashMap<String, Vec<usize>> =
        module.fns.iter().enumerate().fold(
            std::collections::HashMap::new(),
            |mut map, (idx, function)| {
                map.entry(rust_identifier(&function.sig.ident))
                    .or_insert_with(Vec::new)
                    .push(idx);
                map
            },
        );

    let mut synthetic_names: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    // Module-level names the generated code already occupies: declared
    // imports, their generated helpers, and the registration statics.
    let occupied_fn_names: std::collections::BTreeSet<String> = module
        .fns
        .iter()
        .flat_map(|function| {
            let base = rust_identifier(&function.sig.ident);
            [""].into_iter()
                .chain(["_blocking", "_fiber", "_prepare", "_isolated"])
                .map(move |suffix| {
                    let mut name = base.clone();
                    name.push_str(suffix);
                    name
                })
        })
        .collect();
    let static_reg_names: std::collections::BTreeSet<String> = module
        .fns
        .iter()
        .map(|function| {
            format!(
                "{}_{}_IMPORT",
                rust_identifier(&function.sig.ident).to_uppercase(),
                function.sig.inputs.len()
            )
        })
        .collect();
    let mut items = Vec::new();
    let mut eval_items = Vec::new();
    let mut apply_items = Vec::new();
    let mut fiber_items = Vec::new();

    for ((f, options), fn_str) in module.fns.iter().zip(options).zip(wire_names) {
        let process = options.process;
        check_import_signature(f)?;

        let fn_name = &f.sig.ident;
        let rust_fn_name = fn_name.unraw();
        let blocking_fn_name = format_ident!("{}_blocking", rust_fn_name);
        let fiber_fn_name = format_ident!("{}_fiber", rust_fn_name);
        let prepare_fn_name = format_ident!("{}_prepare", rust_fn_name);
        let isolated_fn_name = format_ident!("{}_isolated", rust_fn_name);
        // The eval, apply, and fiber routes are always emitted, so every
        // generated helper name (blocking, fiber, prepare, isolated) must be
        // free of a declaration with the same Rust name. When either side is
        // `#[cfg]`-gated, the collision is only real if both are active, so
        // it defers to a compile-time check instead of rejecting valid
        // mutually exclusive branches outright.
        for generated_name in [
            &blocking_fn_name,
            &fiber_fn_name,
            &prepare_fn_name,
            &isolated_fn_name,
        ] {
            if let Some(others) = declared_name_indices.get(&generated_name.to_string()) {
                for other in others {
                    let message = format!(
                        "cannot generate `{generated_name}` for `{fn_name}` because the module \
                         already declares that name"
                    );
                    let lhs = cfg_predicates(&f.attrs);
                    let rhs = cfg_predicates(&module.fns[*other].attrs);
                    if lhs.is_empty() && rhs.is_empty() {
                        return Err(syn::Error::new_spanned(fn_name, message));
                    }
                    deferred_collisions.push(deferred_collision_check(&lhs, &rhs, &message));
                }
            }
        }
        let fn_vis = &f.vis;
        // Translate the declaration's visibility for one level of module
        // nesting: routes reach exactly what the top-level wrapper reaches.
        let sub_vis: Visibility = rebase_route_visibility(fn_vis);
        // Plain `#[cfg(...)]` gates every generated item for the declaration.
        // A `#[cfg_attr(pred, cfg(inner), ...)]` stays with the
        // callable-facing attributes (functions gate correctly from the raw
        // attribute alone), while its presence predicates become synthesized
        // gates for the registration static and the inventory submission,
        // which must never carry the non-cfg items.
        let fn_cfgs: Vec<&syn::Attribute> =
            f.attrs.iter().filter(|attr| is_gate_attr(attr)).collect();
        let mut derived_gates = Vec::new();
        for attr in f.attrs.iter().filter(|a| a.path().is_ident("cfg_attr")) {
            for predicate in cfg_attr_presence_predicates(attr) {
                derived_gates.push(quote! { #[cfg(#predicate)] });
            }
        }
        let fn_attrs: Vec<&syn::Attribute> = f
            .attrs
            .iter()
            .filter(|attr| !attr.path().is_ident("import") && !is_gate_attr(attr))
            .collect();
        let rust_fn_str = rust_identifier(fn_name);

        let args: Vec<&syn::PatType> = f
            .sig
            .inputs
            .iter()
            .filter_map(|a| match a {
                syn::FnArg::Typed(pt) => Some(pt),
                syn::FnArg::Receiver(_) => None,
            })
            .collect();
        for arg in &args {
            reject_ambiguous_byte_list(&arg.ty, "typed import argument", "encodes")?;
        }
        let arity_usize = args.len();
        let arity = arity_usize as u32;

        // Plain by-value identifier parameters keep their authored names
        // (with `mut` stripped, unless the spelling would collide with a
        // wrapper parameter, a generated local, or a registration static), so
        // callers reading the generated signatures see what they wrote and
        // enclosing bindings named like a generated ident stay legal.
        // Everything else - `ref`/`ref mut` bindings, subpatterns, tuple,
        // wildcard, and struct patterns - binds to a synthetic macro ident
        // built at `Span::mixed_site`, and one explicit shadow item per
        // synthetic name outranks any glob import, so a caller-scope binding
        // with the same spelling never turns the parameter into a refutable
        // constant pattern. The template-local names below are reserved for
        // kept parameters, which is what keeps them collision-free.
        let reserved_names: [&str; 7] = [
            "host",
            "__timeout",
            "__pack",
            "__args",
            "__retire_panic",
            "__reply",
            "dreamvm_nif",
        ];
        let is_reserved_spelling = |unraw: &str| {
            reserved_names.contains(&unraw)
                || unraw.starts_with("__arg_")
                || static_reg_names.contains(unraw)
        };
        let kept_unraw: Vec<String> = args
            .iter()
            .filter_map(|pt| match pt.pat.as_ref() {
                syn::Pat::Ident(pat_ident)
                    if pat_ident.by_ref.is_none()
                        && pat_ident.subpat.is_none()
                        && !is_reserved_spelling(&pat_ident.ident.unraw().to_string()) =>
                {
                    Some(pat_ident.ident.unraw().to_string())
                }
                _ => None,
            })
            .collect();
        // One monotonic counter per signature: each synthetic skips names
        // this module already occupies (declared imports and their
        // generated helpers, so the shadow items never collide) and any
        // kept parameter spelling.
        let mut next_synth = 0usize;
        let arg_bindings: Vec<(TokenStream2, TokenStream2)> = args
            .iter()
            .map(|pt| {
                let ty = &pt.ty;
                if let syn::Pat::Ident(pat_ident) = pt.pat.as_ref()
                    && pat_ident.by_ref.is_none()
                    && pat_ident.subpat.is_none()
                    && !is_reserved_spelling(&pat_ident.ident.unraw().to_string())
                {
                    let ident = &pat_ident.ident;
                    return (quote!( #ident: #ty ), quote!(#ident));
                }
                let ident = loop {
                    let candidate = format!("__arg_{next_synth}");
                    next_synth += 1;
                    if !occupied_fn_names.contains(&candidate)
                        && !kept_unraw.contains(&candidate)
                        && !synthetic_names.contains(&candidate)
                    {
                        synthetic_names.insert(candidate.clone());
                        break proc_macro2::Ident::new(&candidate, Span::mixed_site());
                    }
                };
                (quote!( #ident: #ty ), quote!(#ident))
            })
            .collect();
        let arg_decls: Vec<_> = arg_bindings.iter().map(|(decl, _)| decl.clone()).collect();
        let push_steps: Vec<_> = arg_bindings
            .iter()
            .map(|(_, value)| {
                quote! {
                    __pack.push(&#value)?;
                }
            })
            .collect();
        let drop_steps =
            retire_import_arguments(arg_bindings.iter().map(|(_, value)| value.clone()));

        let ret_shape = import_return_shape(&f.sig.output, options.bare)?;
        let reg_name = format_ident!("{}_{}_IMPORT", rust_fn_str.to_uppercase(), arity);
        let reg_init = quote! {
            dreamvm_nif::imports::BeamModuleImportDeclaration {
                module: #module_str,
                function: #fn_str,
                arity: #arity,
            }
        };

        let sub_reg_path = quote!(&super::#reg_name);
        let sub_ctx = SubmoduleImportCtx {
            fn_vis: &sub_vis,
            fn_cfgs: &fn_cfgs,
            fn_attrs: &fn_attrs,
            fn_name,
            reg_path: &sub_reg_path,
            arity_usize,
            arg_decls: &arg_decls,
            push_steps: &push_steps,
            drop_steps: &drop_steps,
            ret_shape: &ret_shape,
        };
        eval_items.push(build_eval_submodule_items(&sub_ctx, &blocking_fn_name));
        apply_items.push(build_apply_submodule_items(
            &sub_ctx,
            &blocking_fn_name,
            &prepare_fn_name,
        ));
        fiber_items.push(build_fiber_submodule_items(&sub_ctx, &isolated_fn_name));

        let top_reg_path = quote!(&self::#reg_name);
        let top_ctx = SubmoduleImportCtx {
            fn_vis,
            reg_path: &top_reg_path,
            ..sub_ctx
        };
        let wrapper = if process {
            let apply_top =
                build_apply_submodule_items(&top_ctx, &blocking_fn_name, &prepare_fn_name);
            let wrapper_ret = ret_shape.wrapper_result_ty();
            let decode_expr = ret_shape.decode_expr();
            let same_pid_pack = quote! {
                (|| -> ::core::result::Result<dreamvm_nif::imports::ImportArgPack, dreamvm_nif::ImportError> {
                    dreamvm_nif::imports::PrepareProcessImportHost::check_process_import_available(&*host)?;
                    #[allow(unused_mut)]
                    let mut __pack = dreamvm_nif::imports::ImportArgumentEncoder::begin_import_args(&*host, #arity_usize)?;
                    #(#push_steps)*
                    __pack.finish()
                })()
            };
            let mapped_args = ret_shape.map_err_expr(quote!(__args));
            let mapped_fiber = ret_shape.map_err_expr(quote! {
                dreamvm_nif::imports::FiberProcessImportHost::invoke_process_import(
                    host,
                    &self::#reg_name,
                    __args,
                )
            });
            quote! {
                #apply_top

                #(#fn_cfgs)*
                #(#fn_attrs)*
                #[doc = "Run under the exclusive cooperative Fiber context."]
                #fn_vis fn #fiber_fn_name<__H: dreamvm_nif::imports::FiberProcessImportHost>(
                    host: &mut __H,
                    #(#arg_decls),*
                ) -> #wrapper_ret {
                    let __args = #same_pid_pack;
                    #drop_steps
                    let __args = #mapped_args?;
                    let __reply = #mapped_fiber?;
                    #decode_expr
                }
            }
        } else {
            let eval_top = build_eval_submodule_items(&top_ctx, &blocking_fn_name);
            let wrapper_ret = ret_shape.wrapper_result_ty();
            let decode_expr = ret_shape.decode_expr();
            let isolated_pack = quote! {
                (|| -> ::core::result::Result<dreamvm_nif::imports::ImportArgPack, dreamvm_nif::ImportError> {
                    #[allow(unused_mut)]
                    let mut __pack = dreamvm_nif::imports::ImportArgumentEncoder::begin_import_args(&*host, #arity_usize)?;
                    #(#push_steps)*
                    __pack.finish()
                })()
            };
            let mapped_args = ret_shape.map_err_expr(quote!(__args));
            let mapped_fiber = ret_shape.map_err_expr(quote! {
                dreamvm_nif::imports::FiberImportHost::invoke_import_fiber(
                    host,
                    &self::#reg_name,
                    __args,
                    __timeout,
                )
            });
            quote! {
                #eval_top

                #(#fn_cfgs)*
                #(#fn_attrs)*
                #[doc = concat!("Call [`", stringify!(#fn_name), "`] from a scheduler fiber on an isolated BEAM process.")]
                #fn_vis fn #fiber_fn_name<__H: dreamvm_nif::imports::FiberImportHost>(
                    host: &mut __H,
                    #(#arg_decls,)*
                    __timeout: ::core::time::Duration,
                ) -> #wrapper_ret {
                    let __args = #isolated_pack;
                    #drop_steps
                    let __args = #mapped_args?;
                    let __reply = #mapped_fiber?;
                    #decode_expr
                }
            }
        };

        items.push(quote! {
            #(#fn_cfgs)*
            #(#derived_gates)*
            #[allow(non_upper_case_globals)]
            pub(self) static #reg_name: dreamvm_nif::imports::BeamModuleImportDeclaration = #reg_init;

            #(#fn_cfgs)*
            #(#derived_gates)*
            dreamvm_nif::inventory::submit! { #reg_init }

            #wrapper
        });
    }

    // Synthetic parameter idents resolve at this module's scope, so an
    // enclosing binding with the same spelling must never turn one into a
    // refutable constant pattern. One explicit shadow item per name outranks
    // any glob import and makes every generated pattern a plain binding.
    let synthetic_shadows = synthetic_names.iter().map(|name| {
        let ident = proc_macro2::Ident::new(name, Span::call_site());
        quote! {
            /// Shadows same-named enclosing bindings for generated wrapper
            /// parameters (generated by `#[beam_module]`).
            #[doc(hidden)]
            #[allow(dead_code, non_snake_case)]
            fn #ident() {}
        }
    });

    // The three route submodules exist for every import, including a
    // declaration whose Rust name matches one of the module names: a module
    // and a function live in different namespaces.
    let submod_imports = quote! {
        /// Isolated helper-process entrypoints (`Node::eval` semantics with caller-supplied timeout).
        pub mod eval {
            #[allow(unused_imports)]
            use super::*;
            #(#eval_items)*
        }

        /// Same-PID caught entrypoints (`AsyncCtx`, `CallbackCtx`, `SerializedServiceContext`, `ThreadCtx`).
        pub mod apply {
            #[allow(unused_imports)]
            use super::*;
            #(#apply_items)*
        }

        /// Cooperative scheduler [`Fiber`] entrypoints (`same-PID` by default, `_isolated` with timeout).
        pub mod fiber {
            #[allow(unused_imports)]
            use super::*;
            #(#fiber_items)*
        }
    };

    Ok(quote! {
        #(#mod_attrs)*
        #mod_vis mod #mod_name {
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use #nif_path as dreamvm_nif;

            #(#items)*

            #(#synthetic_shadows)*

            #(#deferred_collisions)*

            #submod_imports
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{
        BeamModule, ExpansionTarget, compute_layout_hash_expr, expand_beam_module,
        expand_derive_resource, expand_service, inferred_wire_name,
    };
    use super::{canonical_token_string, option_inner};
    use proc_macro2::Span;
    use quote::quote;
    use syn::{DeriveInput, Ident, LitStr};

    #[test]
    fn canonical_token_string_ignores_formatting_but_keeps_literal_spelling() {
        // Differently formatted spellings of one type canonicalize equally.
        let spaced: syn::Type = syn::parse_str("Option < & 'a str >").expect("type");
        let tight: syn::Type = syn::parse_str("Option<&'a str>").expect("type");
        assert_eq!(
            canonical_token_string(&spaced),
            canonical_token_string(&tight)
        );
        let loose: syn::Type = syn::parse_str("Vec<  Option< [u8 ;   4] > >").expect("type");
        let compact: syn::Type = syn::parse_str("Vec<Option<[u8;4]>>").expect("type");
        assert_eq!(canonical_token_string(&loose), "Vec<Option<[u8;4]>>");
        assert_eq!(
            canonical_token_string(&loose),
            canonical_token_string(&compact)
        );

        // Whitespace inside a literal is part of the type.
        let with_space: syn::Type = syn::parse_str("[u8; { \"a b\".len() }]").expect("type");
        let two_spaces: syn::Type = syn::parse_str("[u8;{\"a  b\".len()}]").expect("type");
        assert_ne!(
            canonical_token_string(&with_space),
            canonical_token_string(&two_spaces),
            "whitespace inside a literal is part of the type"
        );
        assert_eq!(canonical_token_string(&with_space), "[u8;{\"a b\".len()}]");
        assert_eq!(canonical_token_string(&two_spaces), "[u8;{\"a  b\".len()}]");
    }

    #[test]
    fn only_the_spelled_option_is_optional() {
        for spelled in [
            "Option<u8>",
            "std::option::Option<u8>",
            "core::option::Option<u8>",
        ] {
            let ty: syn::Type = syn::parse_str(spelled).expect("type");
            assert!(option_inner(&ty).is_some(), "{spelled} is optional");
        }
        let alias: syn::Type = syn::parse_str("MaybeCount").expect("type");
        assert!(
            option_inner(&alias).is_none(),
            "an alias is an ordinary field"
        );
    }

    /// A header that states an arity does not prove the slots exist, so no
    /// generated tuple decoder may assume an element read succeeds.
    #[test]
    fn tuple_decoders_return_a_typed_error_for_unavailable_slots() {
        let inputs: [DeriveInput; 3] = [
            syn::parse_quote! { #[term(tuple)] struct Pair { left: u32, right: u32 } },
            syn::parse_quote! { enum Msg { Move(i32, i32), Named { x: u8 } } },
            syn::parse_quote! { enum Wrapped { Payload { value: u8 } } },
        ];
        for input in inputs {
            let name = input.ident.to_string();
            let out = crate::beam_codec::expand_beam_decode(input, ExpansionTarget::Component)
                .expect("expands")
                .to_string();
            assert!(!out.contains("unwrap"), "{name} must not unwrap: {out}");
            assert!(
                out.contains("truncated tuple"),
                "{name} must report a missing slot: {out}"
            );
        }
    }

    /// Positional fields never put their label on the wire, so a label past
    /// the atom limit is not a reason to refuse the declaration.
    #[test]
    fn positional_decode_labels_are_not_atom_checked() {
        let long = Ident::new(&"a".repeat(300), Span::call_site());
        let inputs: [DeriveInput; 2] = [
            syn::parse_quote! { #[term(tuple)] struct Pair { #long: u32 } },
            syn::parse_quote! { enum Msg { #[term(tuple)] Move { #long: u32 } } },
        ];
        for input in inputs {
            let expanded = crate::beam_codec::expand_beam_decode(input, ExpansionTarget::Component);
            assert!(expanded.is_ok(), "{:?}", expanded.err());
        }
    }

    fn expand_module_str(module: proc_macro2::TokenStream) -> String {
        let lit: LitStr = syn::parse_quote!("probe_target");
        let module: BeamModule = syn::parse2(module).expect("module parses");
        expand_beam_module(lit, module, ExpansionTarget::Component)
            .expect("expands")
            .to_string()
    }

    #[test]
    fn declaration_cfg_gates_every_generated_item() {
        let out = expand_module_str(quote! {
            mod probe_mod {
                #[import]
                #[cfg(feature = "probe_on")]
                #[deprecated]
                fn gated(x: i64) -> i64;
            }
        });
        let cfg_count = out.matches("# [cfg (feature = \"probe_on\")]").count();
        assert!(
            cfg_count >= 8,
            "cfg gates static, submit, wrappers, and routes: {out}"
        );
        let deprecated_count = out.matches("# [deprecated]").count();
        assert!(
            deprecated_count >= 8,
            "deprecated travels with every generated function: {out}"
        );
        // Callable-facing attributes never land on the registration static or
        // the inventory submission. The static is the first emitted item, so
        // everything before it is module prelude plus its own attributes.
        let static_at = out
            .find("static GATED_1_IMPORT")
            .expect("registration static emitted");
        let prelude = &out[..static_at];
        assert!(
            !prelude.contains("# [deprecated]"),
            "deprecated must stay off the static: {prelude}"
        );
        assert!(
            prelude.contains("# [cfg (feature = \"probe_on\")]"),
            "cfg still gates the static: {prelude}"
        );
        let submit_at = out
            .find("dreamvm_nif :: inventory :: submit !")
            .expect("inventory submission emitted");
        let static_region = &out[static_at..submit_at];
        assert!(
            !static_region.contains("# [deprecated]"),
            "deprecated must stay off the submission: {static_region}"
        );
        assert!(
            static_region.contains("# [cfg (feature = \"probe_on\")]"),
            "cfg still gates the submission: {static_region}"
        );
    }

    #[test]
    fn mutually_exclusive_cfg_collisions_defer_to_compile_time() {
        // The prepare helper collides only if the gated declaration is ever
        // active, so the module expands with a deferred compile-time check.
        let out = expand_module_str(quote! {
            mod probe_mod {
                #[import]
                #[cfg(feature = "probe_gated")]
                fn probe(x: i64) -> i64;
                #[import]
                fn probe_prepare(x: i64) -> i64;
            }
        });
        assert!(out.contains("pub mod eval"), "got: {out}");
        assert!(
            out.contains(":: core :: compile_error !"),
            "an active collision must still be diagnosed: {out}"
        );
        assert!(
            out.contains(r#"# [cfg (all (feature = "probe_gated"))]"#),
            "the deferred check carries both declarations' predicates: {out}"
        );
    }

    #[test]
    fn ungated_collisions_fail_at_the_macro() {
        let error = syn::parse2::<BeamModule>(quote! {
            mod probe_mod {
                #[import]
                fn probe(x: i64) -> i64;
                #[import]
                fn probe_prepare(x: i64) -> i64;
            }
        })
        .expect("parses");
        let lit: LitStr = syn::parse_quote!("probe_target");
        let error = expand_beam_module(lit, error, ExpansionTarget::Component)
            .expect_err("an ungated collision must fail at the macro");
        assert!(
            error
                .to_string()
                .contains("cannot generate `probe_prepare` for `probe`"),
            "got: {error}"
        );

        // The same rule guards duplicate BEAM targets.
        let error = syn::parse2::<BeamModule>(quote! {
            mod probe_mod {
                #[import]
                fn probe(x: i64) -> i64;
                #[import]
                fn probe(x: i64) -> i64;
            }
        })
        .expect("parses");
        let lit: LitStr = syn::parse_quote!("probe_target");
        let error = expand_beam_module(lit, error, ExpansionTarget::Component)
            .expect_err("a duplicate BEAM target must fail at the macro");
        assert!(
            error.to_string().contains("more than one import resolves"),
            "got: {error}"
        );
    }

    #[test]
    fn cfg_attr_presence_gates_defer_with_the_derived_predicate() {
        // `#[cfg_attr(all(), cfg(any()))]` disables the declaration exactly
        // when both predicates hold; the derived presence predicate is
        // `any(not(all()), any())`, which is false here, so the module
        // expands with a deferred check instead of a macro-time error.
        let out = expand_module_str(quote! {
            mod probe_mod {
                #[import]
                #[cfg_attr(all(), cfg(any()))]
                fn probe(x: i64) -> i64;
                #[import]
                fn probe_prepare(x: i64) -> i64;
            }
        });
        assert!(out.contains("pub mod eval"), "got: {out}");
        assert!(
            out.contains(r#"# [cfg (all (any (not (all ()) , any ())))]"#),
            "the deferred check carries the derived cfg_attr predicate: {out}"
        );
        // The registration static and submission receive the synthesized
        // gate, never the raw cfg_attr with its callable-facing items. The
        // static is the first emitted item, so its gates sit in the prelude.
        let static_at = out
            .find("static PROBE_1_IMPORT")
            .expect("registration static emitted");
        let prelude = &out[..static_at];
        assert!(
            prelude.contains("# [cfg (any (not (all ()) , any ()))]"),
            "the derived gate gates the registration: {prelude}"
        );
        assert!(
            !prelude.contains("# [cfg_attr"),
            "the raw cfg_attr stays off the registration: {prelude}"
        );
        let submit_at = out
            .find("dreamvm_nif :: inventory :: submit !")
            .expect("inventory submission emitted");
        let static_region = &out[static_at..submit_at];
        assert!(
            static_region.contains("# [cfg (any (not (all ()) , any ()))]"),
            "the derived gate gates the submission: {static_region}"
        );
        assert!(
            !static_region.contains("# [cfg_attr"),
            "the raw cfg_attr stays off the submission: {static_region}"
        );
    }

    #[test]
    fn nested_cfg_attr_presence_recurses_to_the_innermost_cfg() {
        // `#[cfg_attr(all(), cfg_attr(all(), cfg(feature = "switch")))]`
        // lowers to `any(not(all()), any(not(all()), feature = "switch"))`,
        // which is false while `switch` is off, so a colliding helper only
        // defers to a compile-time check.
        let out = expand_module_str(quote! {
            mod probe_mod {
                #[import]
                #[cfg_attr(all(), cfg_attr(all(), cfg(feature = "switch")))]
                fn probe(x: i64) -> i64;
                #[import]
                fn probe_prepare(x: i64) -> i64;
            }
        });
        assert!(out.contains("pub mod eval"), "got: {out}");
        assert!(
            out.contains(
                r#"# [cfg (all (any (not (all ()) , any (not (all ()) , feature = "switch"))))]"#
            ),
            "the deferred check carries the recursed predicate: {out}"
        );
        let static_at = out
            .find("static PROBE_1_IMPORT")
            .expect("registration static emitted");
        let prelude = &out[..static_at];
        assert!(
            prelude.contains(
                r#"# [cfg (any (not (all ()) , any (not (all ()) , feature = "switch")))]"#
            ),
            "the recursed gate gates the registration: {prelude}"
        );
    }

    #[test]
    fn boolean_cfg_attr_gates_parse_and_defer() {
        // Edition-2024 boolean predicates are not `syn::Meta`, so the body is
        // split at the token level: `cfg_attr(true, cfg(feature = "switch"))`
        // lowers to `any(not(true), feature = "switch")`, which is false
        // while `switch` is off.
        let out = expand_module_str(quote! {
            mod probe_mod {
                #[import]
                #[cfg_attr(true, cfg(feature = "switch"))]
                fn probe(x: i64) -> i64;
                #[import]
                fn probe_prepare(x: i64) -> i64;
            }
        });
        assert!(out.contains("pub mod eval"), "got: {out}");
        assert!(
            out.contains(r#"# [cfg (all (any (not (true) , feature = "switch")))]"#),
            "the deferred check carries the boolean-guard predicate: {out}"
        );
    }

    #[test]
    fn nested_boolean_cfg_attr_gates_recurse() {
        let out = expand_module_str(quote! {
            mod probe_mod {
                #[import]
                #[cfg_attr(true, cfg_attr(false, cfg(feature = "switch")))]
                fn probe(x: i64) -> i64;
                #[import]
                fn probe_prepare(x: i64) -> i64;
            }
        });
        assert!(
            out.contains(
                r#"# [cfg (all (any (not (true) , any (not (false) , feature = "switch"))))]"#
            ),
            "the recursed predicate mixes boolean and feature guards: {out}"
        );
    }

    #[test]
    fn variant_level_boolean_cfg_attr_gates_the_layout_hash() {
        let input: DeriveInput = syn::parse_quote! {
            enum Probed {
                #[cfg_attr(true, cfg(feature = "switch"))]
                GhostOff,
                #[cfg_attr(false, cfg(feature = "switch"))]
                Kept,
                #[cfg_attr(true, cfg_attr(false, cfg(feature = "switch")))]
                NestedKept,
            }
        };
        let resources = Ident::new("dreamvm_resources", Span::call_site());
        let emitted = compute_layout_hash_expr(&input, &resources).to_string();
        let normalized = normalize_tokens(&emitted);
        // `GhostOff` is disabled while `switch` is off, so its block is
        // cfg-gated away and the implicit discriminants of the kept variants
        // start at zero.
        assert!(
            normalized.contains(r#"#[cfg(all(any(not(true),feature="switch")))]{"#),
            "the boolean-gated variant block carries its gate: {emitted}"
        );
        assert!(
            normalized.contains(r#"#[cfg(all(any(not(false),feature="switch")))]{"#),
            "the false-guarded variant stays gated on its inner predicate: {emitted}"
        );
        assert!(
            normalized.contains(r#"#[cfg(all(any(not(true),any(not(false),feature="switch"))))]{"#),
            "the nested boolean guard recurses: {emitted}"
        );
        assert!(normalized.contains(r#"str("Kept")"#), "got: {emitted}");
    }

    #[test]
    fn variant_level_nested_cfg_attr_gates_the_layout_hash() {
        let input: DeriveInput = syn::parse_quote! {
            enum Probed {
                #[cfg_attr(all(), cfg_attr(all(), cfg(feature = "switch")))]
                Ghost,
                Present,
            }
        };
        let resources = Ident::new("dreamvm_resources", Span::call_site());
        let emitted = compute_layout_hash_expr(&input, &resources).to_string();
        let normalized = normalize_tokens(&emitted);
        assert!(
            normalized
                .contains(r#"#[cfg(all(any(not(all()),any(not(all()),feature="switch"))))]{"#,),
            "the variant block carries the recursed gate: {emitted}"
        );
        assert!(normalized.contains(r#"str("Present")"#), "got: {emitted}");
    }

    #[test]
    fn every_prior_target_pair_is_checked() {
        // Three declarations sharing one BEAM target: the disabled middle
        // one defers its pair, but the two ungated ones (#1 and #3) must
        // still fail at the macro.
        let error = syn::parse2::<BeamModule>(quote! {
            mod probe_mod {
                #[import]
                fn probe(x: i64) -> i64;
                #[import]
                #[cfg(any())]
                fn probe(x: i64) -> i64;
                #[import]
                fn probe(x: i64) -> i64;
            }
        })
        .expect("parses");
        let lit: LitStr = syn::parse_quote!("probe_target");
        let error = expand_beam_module(lit, error, ExpansionTarget::Component)
            .expect_err("the active outer pair must fail at the macro");
        assert!(
            error.to_string().contains("more than one import resolves"),
            "got: {error}"
        );
    }

    #[test]
    fn mutually_exclusive_beam_targets_defer_to_compile_time() {
        let out = expand_module_str(quote! {
            mod probe_mod {
                #[import]
                #[cfg(feature = "probe_gated")]
                fn probe(x: i64) -> i64;
                #[import]
                #[cfg(feature = "probe_other")]
                fn probe(x: i64) -> i64;
            }
        });
        assert!(
            out.contains(":: core :: compile_error !"),
            "an active duplicate target must still be diagnosed: {out}"
        );
        assert!(
            out.contains(r#"# [cfg (all (feature = "probe_gated" , feature = "probe_other"))]"#),
            "the deferred check carries both declarations' predicates: {out}"
        );
    }

    #[test]
    fn route_visibility_rebases_for_module_nesting() {
        let out = expand_module_str(quote! {
            mod probe_mod {
                #[import]
                pub fn open_one(x: i64) -> i64;
                #[import]
                pub(crate) fn crate_one(x: i64) -> i64;
                #[import]
                fn hidden_one(x: i64) -> i64;
                #[import]
                pub(super) fn parent_one(x: i64) -> i64;
                #[import]
                pub(self) fn own_one(x: i64) -> i64;
                #[import]
                pub(in self::nest) fn nested_one(x: i64) -> i64;
                #[import]
                pub(in super::nest) fn sibling_one(x: i64) -> i64;
                #[import]
                pub(in crate::nest) fn anchored_one(x: i64) -> i64;
            }
        });
        assert!(out.contains("pub fn open_one"), "got: {out}");
        assert!(out.contains("pub (crate) fn crate_one"), "got: {out}");
        assert!(
            out.contains("pub (super) fn hidden_one"),
            "private declaration must not widen its routes: {out}"
        );
        assert!(
            out.contains("pub (in super :: super) fn parent_one"),
            "pub(super) rebases one module outward: {out}"
        );
        assert!(
            out.contains("pub (super) fn own_one"),
            "pub(self) rebases to pub(super): {out}"
        );
        assert!(
            out.contains("pub (in super :: nest) fn nested_one"),
            "pub(in self::..) rebases its leading segment: {out}"
        );
        assert!(
            out.contains("pub (in super :: super :: nest) fn sibling_one"),
            "pub(in super::..) prepends one super: {out}"
        );
        assert!(
            out.contains("pub (in crate :: nest) fn anchored_one"),
            "crate-anchored visibility is depth-independent: {out}"
        );
    }

    #[test]
    fn route_submodules_survive_a_declared_route_name() {
        let out = expand_module_str(quote! {
            mod probe_mod {
                #[import]
                fn eval(x: i64) -> i64;
                #[import]
                fn other(x: i64) -> i64;
            }
        });
        assert!(out.contains("pub mod eval"), "got: {out}");
        assert!(out.contains("pub mod apply"), "got: {out}");
        assert!(out.contains("pub mod fiber"), "got: {out}");
    }

    #[test]
    fn isolated_and_prepare_route_names_cannot_collide() {
        let error = syn::parse2::<BeamModule>(quote! {
            mod probe_mod {
                #[import]
                fn probe(x: i64) -> i64;
                #[import]
                fn probe_isolated(x: i64) -> i64;
            }
        })
        .expect("parses");
        let lit: LitStr = syn::parse_quote!("probe_target");
        let error = expand_beam_module(lit, error, ExpansionTarget::Component)
            .expect_err("an isolated helper name collision must be diagnosed");
        assert!(
            error
                .to_string()
                .contains("cannot generate `probe_isolated` for `probe`"),
            "got: {error}"
        );

        let parsed: BeamModule = syn::parse2(quote! {
            mod probe_mod {
                #[import]
                fn probe(x: i64) -> i64;
                #[import]
                fn probe_prepare(x: i64) -> i64;
            }
        })
        .expect("parses");
        let lit: LitStr = syn::parse_quote!("probe_target");
        let error = expand_beam_module(lit, parsed, ExpansionTarget::Component)
            .expect_err("a prepare helper name collision must be diagnosed");
        assert!(
            error
                .to_string()
                .contains("cannot generate `probe_prepare` for `probe`"),
            "got: {error}"
        );
    }

    #[test]
    fn generated_wrappers_bind_arguments_with_macro_idents() {
        let out = expand_module_str(quote! {
            mod probe_mod {
                #[import]
                fn pair((left, right): (String, i64)) -> i64;
                #[import]
                fn ignored(_: String) -> i64;
                #[import]
                fn named(ordinary: i64) -> i64;
                #[import]
                fn mutable(mut count: i64) -> i64;
                #[import]
                fn referencing(ref raw: i64) -> i64;
                #[import]
                fn aliased(r#host: i64) -> i64;
                #[import]
                fn named_module(r#type: i64) -> i64;
            }
        });
        // Ordinary identifier parameters keep their authored names, with
        // `mut` stripped so deny(unused_mut) never fires on the wrapper.
        assert!(out.contains("ordinary : i64"), "got: {out}");
        assert!(out.contains("push (& ordinary)"), "got: {out}");
        assert!(
            out.contains("retire_import_argument (ordinary , & mut __retire_panic)"),
            "got: {out}"
        );
        assert!(out.contains("count : i64"), "kept mut stripped: {out}");
        assert!(!out.contains("mut count"), "mut must be stripped: {out}");
        // `ref` bindings and keyword aliases colliding with a wrapper
        // parameter fall back to synthetic macro idents.
        assert!(!out.contains("ref raw"), "ref bindings rename: {out}");
        assert!(!out.contains("r#host : i64"), "aliased host renames: {out}");
        // Raw-identifier parameters keep their authored spelling, and the
        // registration reference is module-qualified so a kept name can
        // never capture it.
        assert!(out.contains("r#type : i64"), "got: {out}");
        let reg_refs: Vec<String> = out
            .matches(":: NAMED_MODULE_1_IMPORT")
            .map(|_| ":: NAMED_MODULE_1_IMPORT".to_string())
            .collect();
        assert!(
            out.contains("& self :: NAMED_MODULE_1_IMPORT"),
            "qualified refs {reg_refs:?} in: {out}"
        );
        assert!(
            !out.contains("fn id ()"),
            "kept names never emit shadow items: {out}"
        );
        assert!(out.contains("__arg_0 : (String , i64)"), "got: {out}");
        assert!(out.contains("push (& __arg_0)"), "got: {out}");
        assert!(
            out.contains("retire_import_argument (__arg_0 , & mut __retire_panic)"),
            "got: {out}"
        );
        assert!(
            !out.contains("push (& (left"),
            "patterns stay out of value position: {out}"
        );
        assert!(
            !out.contains("push (& _)"),
            "patterns stay out of value position: {out}"
        );
        assert!(
            !out.contains("retire_import_argument (_,"),
            "patterns stay out of value position: {out}"
        );
        assert!(out.contains("host : &"), "host parameter retained: {out}");
    }

    fn normalize_tokens(tokens: &str) -> String {
        tokens.chars().filter(|c| !c.is_whitespace()).collect()
    }

    #[test]
    fn enums_without_discriminants_keep_the_ordinal_hash() {
        let input: DeriveInput = syn::parse_quote! {
            enum Mixed { A(u8), B }
        };
        let resources = Ident::new("dreamvm_resources", Span::call_site());
        let emitted = compute_layout_hash_expr(&input, &resources).to_string();
        let normalized = normalize_tokens(&emitted);
        assert!(
            !normalized.contains("(Mixed::"),
            "ordinal-only enums must not evaluate variants: {emitted}"
        );
        assert!(normalized.contains(r#"str("A")"#), "got: {emitted}");
    }

    #[test]
    fn resource_helper_attributes_must_be_single() {
        let input: DeriveInput = syn::parse_quote! {
            #[resource(name = "probe_a")]
            #[resource(on_owner_down = probe_down)]
            struct Probe;
        };
        let error = expand_derive_resource(input, ExpansionTarget::Component)
            .expect_err("a repeated helper attribute must be rejected");
        assert!(
            error.to_string().contains("duplicate `#[resource(...)]`"),
            "got: {error}"
        );
    }

    #[test]
    fn bare_resource_helper_names_the_owner_down_option() {
        let input: DeriveInput = syn::parse_quote! {
            #[resource]
            struct Probe;
        };
        let error = expand_derive_resource(input, ExpansionTarget::Component)
            .expect_err("a bare helper attribute must be rejected");
        assert!(error.to_string().contains("on_owner_down"), "got: {error}");
    }

    #[test]
    fn service_migrate_option_must_be_decided_once() {
        let input: DeriveInput = syn::parse_quote! {
            #[reload_service(migrate = true, migrate = false)]
            struct ProbeService;
        };
        let error = expand_service(input, ExpansionTarget::Component)
            .expect_err("conflicting migrate settings must be rejected");
        assert!(
            error.to_string().contains("duplicate `migrate` option"),
            "got: {error}"
        );

        let input: DeriveInput = syn::parse_quote! {
            #[reload_service(migrate = true)]
            #[reload_service(migrate = false)]
            struct ProbeService;
        };
        let error = expand_service(input, ExpansionTarget::Component)
            .expect_err("conflicting helpers must reject the migrate conflict");
        assert!(
            error.to_string().contains("duplicate `migrate` option"),
            "got: {error}"
        );
    }

    #[test]
    fn inferred_names_handle_raw_identifiers_acronyms_and_digits() {
        let cases = [
            ("TCPReady", "tcp_ready"),
            ("HTTP2Server", "http2_server"),
            ("version2ID", "version2_id"),
            ("already_snake", "already_snake"),
        ];
        for (rust, beam) in cases {
            assert_eq!(
                inferred_wire_name(&Ident::new(rust, Span::call_site())),
                beam
            );
        }

        assert_eq!(
            inferred_wire_name(&Ident::new_raw("type", Span::call_site())),
            "type"
        );
    }

    #[test]
    fn beam_module_rejects_non_import_items() {
        use super::BeamModule;
        use quote::quote;

        let cases = [
            quote! { struct Shared { id: i64 } },
            quote! { type Alias = i64; },
            quote! { const LIMIT: usize = 10; },
            quote! { use std::time::Duration; },
        ];
        for item in cases {
            let err = syn::parse2::<BeamModule>(quote! {
                mod test_mod {
                    #item
                }
            })
            .err()
            .expect("non-import items must be rejected");
            assert!(
                err.to_string().contains(
                    "`#[beam_module]` blocks may only contain `#[import] fn ...;` declarations"
                ),
                "expected declaration rejection, got: {err}"
            );
        }
    }

    #[test]
    fn beam_module_rejects_function_with_body() {
        use super::BeamModule;
        use quote::quote;

        let err = syn::parse2::<BeamModule>(quote! {
            mod test_mod {
                #[import]
                fn compute(x: i64) -> i64 {
                    x
                }
            }
        })
        .err()
        .expect("function with body must be rejected");
        assert!(
            err.to_string()
                .contains("`#[beam_module]` imports are body-less declarations"),
            "expected body-less rejection, got: {err}"
        );
    }

    #[test]
    fn beam_module_allows_bodyless_async_to_reach_check_import_signature() {
        use super::{BeamModule, check_import_signature};
        use quote::quote;

        let parsed = syn::parse2::<BeamModule>(quote! {
            mod test_mod {
                #[import]
                async fn compute(x: i64) -> i64;
            }
        })
        .expect("body-less async fn parses in BeamModule");
        assert_eq!(parsed.fns.len(), 1);
        let err = check_import_signature(&parsed.fns[0])
            .expect_err("check_import_signature must reject async declarations");
        assert!(
            err.to_string()
                .contains("import declarations cannot be `async`"),
            "expected async rejection, got: {err}"
        );
    }
}
