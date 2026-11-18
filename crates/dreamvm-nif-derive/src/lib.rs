//! Derive macros and attributes for the typed Rust and BEAM boundary.
//!
//! Generate canonical `Encode` and `Decode` implementations for Rust
//! structs and enums, plus typed request bindings, NIF resource types, BEAM
//! module imports. Each macro resolves its
//! generated runtime paths through `dreamvm-native` when the consumer depends
//! on the SDK facade, or through the matching component crate for direct
//! consumers, and preserves Cargo dependency renames.
//!
//! # Quick start
//!
//! ```ignore
//! use dreamvm_native::{Decode, Encode};
//!
//! // A named struct encodes to a BEAM map keyed by snake-case field names.
//! #[derive(Encode, Decode)]
//! struct Config {
//!     pool_size: u32,
//!     // an absent key decodes to None
//!     label: Option<String>,
//! }
//!
//! // Unit variants encode to atoms; variants with fields encode to tagged
//! // tuples.
//! #[derive(Encode, Decode)]
//! enum Reply {
//!     ok,
//!     error { reason: String },
//! }
//! ```
//!
//! # Wire shapes
//!
//! BEAM interchange favors maps for records and tagged tuples for tagged
//! unions. The derives pick a shape from the Rust type and the `#[term(...)]`
//! attributes:
//!
//! - A named struct encodes to a BEAM map keyed by the canonical snake-case
//!   field name. `#[term(tuple)]` or `#[term(tag = "name")]` selects a tagged
//!   tuple `{tag, f0, f1, ...}` instead.
//! - A tuple struct encodes to a tagged tuple whose tag defaults to the
//!   snake-case type name.
//! - An enum unit variant encodes to an atom. A variant with fields encodes to
//!   a tagged tuple `{tag, ...}`; a named variant defaults to `{tag, #{...}}`
//!   unless `#[term(tuple)]` makes its fields positional.
//!
//! Field and variant names follow canonical snake case: acronym runs stay
//! together (`TCPReady` becomes `tcp_ready`) and raw-identifier prefixes are
//! stripped (`r#type` becomes `type`). `#[term(rename = "...")]` emits an
//! explicit name verbatim. `#[term(default)]` lets a map field fall back to
//! `Default` when its key is absent. `#[term(byte_list)]` confirms that a
//! `Vec<u8>` field carries an integer list rather than a binary; a direct
//! `Vec<u8>` boundary type is rejected so the shape is never ambiguous.
//! `#[beam_module]` uses `ByteList` for that integer-list
//! shape and `Bytes` for a binary, with the same rejection rule.
//!
//! Generated decoders compare atom names by value without interning input, and
//! reject duplicate map keys and duplicate variant tags when the Rust type
//! compiles.
//!
//! # Main entry points
//!
//! - [`Encode`] / [`Decode`]: derive the term codec for a
//!   struct or enum.
//! - [`Request`]: mark a type as a typed synchronous request paired with
//!   `#[reply(Type)]`.
//! - [`resource`]: register a NIF resource type for `dreamvm:resource_info`.
//! - [`beam_module`]: generate typed Rust calls into a BEAM module's functions.
//!
//! # Related crates
//!
//! - `dreamvm-nif` defines the `Encode` and `Decode`
//!   traits the derives implement.
//! - `dreamvm-resources` defines the `NifResource` trait the `#[resource]`
//!   attribute implements.
//! - `dreamvm-messaging` defines the `Request` trait the `Request` derive
//!   implements.
//! - `dreamvm-native` is the SDK facade. Application crates depend on it and
//!   the macros route generated paths through its hidden re-exports.
//!
//! # Stance
//!
//! This is a procedural-macro crate. It emits trait implementations and
//! inventory registrations that resolve against the consumer's chosen crate
//! set, and contributes no runtime code of its own.

mod beam_codec;

use heck::ToSnakeCase;
use proc_macro::TokenStream;
use proc_macro_crate::{FoundCrate, crate_name};
use proc_macro2::{Span, TokenStream as TokenStream2};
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
    crate_name("dreamvm-native")
        .map(|found| found_crate_path(found, "dreamvm_native"))
        .unwrap_or_else(|_| quote!(::dreamvm_native))
}

/// Resolve a generated-code path through `dreamvm-native` when the caller uses
/// the SDK facade, falling back to the component crate for direct consumers.
/// `proc-macro-crate` also preserves Cargo dependency renames.
fn sdk_component_path(component: SdkComponent, target: ExpansionTarget) -> TokenStream2 {
    if matches!(target, ExpansionTarget::NativeFacade) {
        let facade = native_facade_path();
        return match component {
            SdkComponent::Nif => quote!(#facade::__private::nif),
            SdkComponent::Messaging => quote!(#facade::__private::messaging),
            SdkComponent::Resources => quote!(#facade::__private::resources),
        };
    }

    let direct = match component {
        SdkComponent::Nif => crate_name("dreamvm-nif")
            .ok()
            .map(|found| found_crate_path(found, "dreamvm_nif")),
        SdkComponent::Messaging => crate_name("dreamvm-messaging")
            .ok()
            .map(|found| found_crate_path(found, "dreamvm_messaging")),
        // `#[resource]` is re-exported by dreamvm-nif, which owns the supported
        // component facade for resources.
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
            }),
    };
    if let Some(direct) = direct {
        return direct;
    }

    let (package, canonical) = match component {
        SdkComponent::Nif => ("dreamvm-nif", "dreamvm_nif"),
        SdkComponent::Messaging => ("dreamvm-messaging", "dreamvm_messaging"),
        SdkComponent::Resources => ("dreamvm-resources", "dreamvm_resources"),
    };
    crate_name(package)
        .map(|found| found_crate_path(found, canonical))
        .unwrap_or_else(|_| {
            let ident = Ident::new(canonical, Span::call_site());
            quote!(::#ident)
        })
}

fn found_crate_path(found: FoundCrate, canonical: &str) -> TokenStream2 {
    let name = match found {
        // Integration tests of a package are separate crates, so `crate` is
        // wrong there. Each component crate exposes its canonical self alias.
        FoundCrate::Itself => canonical.to_owned(),
        FoundCrate::Name(name) => name,
    };
    let ident = Ident::new(&name, Span::call_site());
    quote!(::#ident)
}

/// Parsed `#[term(...)]` options on a container, field, or variant.
#[derive(Default)]
struct TermAttrs {
    rename: Option<String>,
    tag: Option<String>,
    tuple: bool,
    default: bool,
    byte_list: bool,
}

/// OTP's atom length cap. The runtime converts every emitted wire name with
/// `Atom::known`, which panics past it, so the macros reject longer names.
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
    check_atom_length(&lit.value(), &lit)?;
    Ok(lit.value())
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
            } else if meta.path.is_ident("byte_list") {
                if out.byte_list {
                    return Err(meta.error("duplicate `byte_list` option"));
                }
                out.byte_list = true;
            } else if meta.path.is_ident("rename") {
                if out.rename.is_some() {
                    return Err(meta.error("duplicate `rename` option"));
                }
                out.rename = Some(parse_wire_name(&meta)?);
            } else if meta.path.is_ident("tag") {
                if out.tag.is_some() {
                    return Err(meta.error("duplicate `tag` option"));
                }
                out.tag = Some(parse_wire_name(&meta)?);
            } else {
                return Err(meta.error(
                    "unknown `#[term(...)]` option; expected one of: `tuple`, \
                     `tag = \"...\"`, `rename = \"...\"`, `default`, \
                     `byte_list`",
                ));
            }
            Ok(())
        })?;
    }
    Ok(out)
}

fn validate_unique_map_fields(
    fields: &syn::punctuated::Punctuated<syn::Field, Token![,]>,
) -> syn::Result<()> {
    let mut names = std::collections::HashSet::new();
    for field in fields {
        let ident = field.ident.as_ref().expect("named field has an identifier");
        let attrs = parse_term_attrs(&field.attrs)?;
        let name = match attrs.rename {
            Some(name) => name,
            None => checked_wire_name(ident)?,
        };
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
        let tag = match attrs.rename {
            Some(tag) => tag,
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
    match &input.data {
        Data::Struct(data) => {
            if container.rename.is_some() || container.default || container.byte_list {
                return Err(syn::Error::new_spanned(
                    input,
                    "a struct supports `#[term(tuple)]` or `#[term(tag = \"...\")]`; `rename`, `default`, and `byte_list` belong on fields",
                ));
            }
            validate_field_attribute_locations(
                &data.fields,
                is_tuple_shaped(&container, &data.fields),
            )?;
        }
        Data::Enum(data) => {
            if container.rename.is_some()
                || container.tag.is_some()
                || container.tuple
                || container.default
                || container.byte_list
            {
                return Err(syn::Error::new_spanned(
                    input,
                    "an enum container takes no `#[term(...)]` options; put `rename` or `tuple` on individual variants",
                ));
            }
            for variant in &data.variants {
                let attrs = parse_term_attrs(&variant.attrs)?;
                if attrs.tag.is_some() || attrs.default || attrs.byte_list {
                    return Err(syn::Error::new_spanned(
                        variant,
                        "an enum variant supports `#[term(rename = \"...\")]` and, for a named variant, `#[term(tuple)]`",
                    ));
                }
                if attrs.tuple && !matches!(variant.fields, Fields::Named(_)) {
                    return Err(syn::Error::new_spanned(
                        variant,
                        "`#[term(tuple)]` is only needed on a named enum variant; unnamed variants are already tagged tuples",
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
        let contains_vec_u8 = contains_vec_u8(&field.ty);
        if contains_vec_u8 && !attrs.byte_list {
            return Err(syn::Error::new_spanned(
                field,
                "`Vec<u8>` has BEAM list semantics, not binary semantics; use `Bytes` for binary data, or add `#[term(byte_list)]` if the list shape is intentional",
            ));
        }
        if attrs.byte_list && !contains_vec_u8 {
            return Err(syn::Error::new_spanned(
                field,
                "`#[term(byte_list)]` only applies to a field containing `Vec<u8>`",
            ));
        }
        if tuple_shaped {
            if attrs.rename.is_some() || attrs.tag.is_some() || attrs.tuple || attrs.default {
                return Err(syn::Error::new_spanned(
                    field,
                    "`rename` and `default` apply only to map fields; tuple fields are positional",
                ));
            }
        } else if attrs.tuple || attrs.tag.is_some() {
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

/// The Rust spelling without a raw-identifier prefix.
fn rust_identifier(ident: &Ident) -> String {
    ident.unraw().to_string()
}

/// The canonical BEAM name inferred from a Rust identifier.
///
/// Raw identifiers name the underlying word (`r#type` -> `type`), while
/// acronym runs stay together (`TCPReady` -> `tcp_ready`). Explicit wire-name
/// attributes bypass this conversion.
fn inferred_wire_name(ident: &Ident) -> String {
    rust_identifier(ident).to_snake_case()
}

fn checked_wire_name(ident: &Ident) -> syn::Result<String> {
    let name = inferred_wire_name(ident);
    check_atom_length(&name, ident)?;
    Ok(name)
}

/// The inner type of a surface `Option<..>`, else `None`. Map decode treats an
/// absent field of this type as `None`, distinct from a present value; map
/// encoding omits the key when the field is `None`.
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

/// Visit every field carried by a struct or enum.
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

/// Add the codec bound required by every field that crosses the wire.
///
/// Bounds belong on field types rather than every generic parameter. This
/// accepts wrappers such as `Wire<T>: Encode` whose implementation does not
/// require `T: Encode`, while still inferring the ordinary `Envelope<T>` bound.
/// Map-shaped `Option<T>` fields encode and decode their inner value directly,
/// so their bound is attached to `T`.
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

/// Return the largest field subtrees that contain generic parameters without
/// also containing the type whose implementation is being generated.
///
/// A bound such as `Vec<Tree<T>>: Encode` asks the trait solver to prove the
/// implementation it is currently selecting. Descending through that field
/// instead lets `(T, Tree<T>)` contribute `T: Encode` while the recursive
/// subtree contributes no redundant bound.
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

/// True when a struct's shape is the tagged-tuple (record) form rather than the
/// map default: named fields with `#[term(tuple)]` or `#[term(tag = "...")]`,
/// or any tuple struct.
fn is_tuple_shaped(container: &TermAttrs, fields: &Fields) -> bool {
    !matches!(fields, Fields::Named(_)) || container.tuple || container.tag.is_some()
}

/// Derive `BeamEncode`: write this type directly into any zero-AST `TermSink`.
/// Supports the same `#[term(...)]` container, field, and variant attributes as [`Encode`].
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

/// Derive `BeamDecode`: decode this type directly from a `'turn`-branded
/// `TurnDecoder` with `FlatMapFieldCache` 1-slot IC and zero-copy borrowed
/// `&'a str` / `&'a [u8]` support.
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
// #[derive(Encode)]
// ===========================================================================

/// Derive `Encode`: encode this type into the term sink. See the crate docs for
/// the container/field/variant `#[term(...)]` options.
#[proc_macro_derive(Encode, attributes(term))]
pub fn derive_encode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_encode(input, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[allow(non_snake_case)]
#[proc_macro_derive(NativeEncode, attributes(term))]
pub fn derive_native_encode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_encode(input, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_encode(input: DeriveInput, target: ExpansionTarget) -> syn::Result<TokenStream2> {
    validate_term_attribute_locations(&input)?;
    let ident = &input.ident;
    let container = parse_term_attrs(&input.attrs)?;
    let nif_path = sdk_component_path(SdkComponent::Nif, target);

    let mut generics = input.generics.clone();
    bound_codec_fields(
        &mut generics,
        &input.data,
        ident,
        &quote!(dreamvm_nif::Encode),
        false,
    )?;
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    if matches!(input.data, Data::Union(_)) {
        return Err(syn::Error::new(
            input.span(),
            "Encode cannot be derived for unions",
        ));
    }
    let selected_count = selected_encode_role_count_body(&input.data)?;
    let selected_body = match &input.data {
        Data::Struct(data) => selected_encode_struct_body(&container, ident, &data.fields)?,
        Data::Enum(data) => selected_encode_enum_body(data)?,
        Data::Union(_) => unreachable!("unions were rejected above"),
    };

    Ok(quote! {
        const _: () = {
            #[allow(unused_imports)]
            use #nif_path as dreamvm_nif;


                    impl #impl_generics dreamvm_nif::Encode for #ident #ty_generics #where_clause {
                        fn owned_role_count(&self) -> usize {
                            #selected_count
                        }

                        fn encode<'__dreamvm_build>(
                            &self,
                            __context: &mut dreamvm_nif::EncodeContext<'__dreamvm_build, '_>,
                        ) -> ::core::result::Result<
                            dreamvm_nif::__private::BuiltTerm<'__dreamvm_build>,
                            dreamvm_nif::__private::RegionSetTermBuildRejection,
                        > {
                            #selected_body
                        }
                    }

        };
    })
}

fn selected_encode_role_count_body(data: &Data) -> syn::Result<TokenStream2> {
    match data {
        Data::Struct(data) => {
            let counts = data.fields.iter().enumerate().map(|(index, field)| {
                let access = match &field.ident {
                    Some(ident) => quote!(&self.#ident),
                    None => {
                        let index = syn::Index::from(index);
                        quote!(&self.#index)
                    }
                };
                quote!(dreamvm_nif::Encode::owned_role_count(#access))
            });
            Ok(quote!(0usize #(.saturating_add(#counts))*))
        }
        Data::Enum(data) => {
            let arms = data.variants.iter().map(|variant| {
                let ident = &variant.ident;
                match &variant.fields {
                    Fields::Unit => quote!(Self::#ident => 0usize),
                    Fields::Unnamed(fields) => {
                        let bindings = (0..fields.unnamed.len())
                            .map(|index| format_ident!("__field_{index}"))
                            .collect::<Vec<_>>();
                        quote! {
                            Self::#ident(#(#bindings),*) =>
                                0usize #(.saturating_add(
                                    dreamvm_nif::Encode::owned_role_count(#bindings)
                                ))*
                        }
                    }
                    Fields::Named(fields) => {
                        let bindings = fields
                            .named
                            .iter()
                            .map(|field| field.ident.as_ref().expect("named field"))
                            .collect::<Vec<_>>();
                        quote! {
                            Self::#ident { #(#bindings),* } =>
                                0usize #(.saturating_add(
                                    dreamvm_nif::Encode::owned_role_count(#bindings)
                                ))*
                        }
                    }
                }
            });
            Ok(quote!(match self { #(#arms),* }))
        }
        Data::Union(_) => Err(syn::Error::new(Span::call_site(), "union encode")),
    }
}

fn selected_encode_struct_body(
    container: &TermAttrs,
    ident: &Ident,
    fields: &Fields,
) -> syn::Result<TokenStream2> {
    if is_tuple_shaped(container, fields) {
        let tag = match &container.tag {
            Some(tag) => tag.clone(),
            None => checked_wire_name(ident)?,
        };
        let values = fields.iter().enumerate().map(|(index, field)| {
            let access = match &field.ident {
                Some(ident) => quote!(&self.#ident),
                None => {
                    let index = syn::Index::from(index);
                    quote!(&self.#index)
                }
            };
            quote!(dreamvm_nif::Encode::encode(#access, __context)?)
        });
        Ok(quote! {
            let __tag = {
                static __TAG: ::std::sync::LazyLock<dreamvm_nif::__private::Atom> =
                    ::std::sync::LazyLock::new(|| dreamvm_nif::__private::known_atom(#tag));
                __context.atom((*__TAG).clone())?
            };
            let __fields = [__tag, #(#values),*];
            __context.tuple(&__fields)
        })
    } else {
        let Fields::Named(named) = fields else {
            unreachable!("non-tuple-shaped structs always have named fields")
        };
        validate_unique_map_fields(&named.named)?;
        let mut field_entries = Vec::new();
        for field in &named.named {
            let id = field.ident.as_ref().expect("named field");
            let attrs = parse_term_attrs(&field.attrs)?;
            let key = match attrs.rename {
                Some(key) => key,
                None => checked_wire_name(id)?,
            };
            field_entries.push((key, field, quote!(&self.#id)));
        }
        field_entries.sort_by(|left, right| left.0.cmp(&right.0));
        let pushes = field_entries
            .into_iter()
            .map(|(key, field, value)| selected_map_pair_push(field, &key, value))
            .collect::<Vec<_>>();
        Ok(quote! {
            let mut __pairs = ::std::vec::Vec::new();
            #(#pushes)*
            __context.ordered_atom_map(&__pairs)
        })
    }
}

/// Push one named field into an encode-side map. `value` is a reference to the
/// field. An `Option` field omits its key when `None`: the decoder reads a
/// present key as the inner value, so `nil` would not round-trip.
fn selected_map_pair_push(field: &syn::Field, key: &str, value: TokenStream2) -> TokenStream2 {
    let key_atom = quote! {
        {
            static __KEY: ::std::sync::LazyLock<dreamvm_nif::__private::Atom> =
                ::std::sync::LazyLock::new(|| dreamvm_nif::__private::known_atom(#key));
            (*__KEY).clone()
        }
    };
    if option_inner(&field.ty).is_some() {
        quote! {
            if let ::core::option::Option::Some(__value) = #value {
                __pairs.push((
                    #key_atom,
                    dreamvm_nif::Encode::encode(__value, __context)?,
                ));
            }
        }
    } else {
        quote! {
            __pairs.push((
                #key_atom,
                dreamvm_nif::Encode::encode(#value, __context)?,
            ));
        }
    }
}

fn selected_encode_enum_body(data: &syn::DataEnum) -> syn::Result<TokenStream2> {
    let mut arms = Vec::new();
    for variant in &data.variants {
        let ident = &variant.ident;
        let attrs = parse_term_attrs(&variant.attrs)?;
        let tag = match attrs.rename {
            Some(rename) => rename,
            None => checked_wire_name(ident)?,
        };
        match &variant.fields {
            Fields::Unit => arms.push(quote! {
                Self::#ident => {
                    static __TAG: ::std::sync::LazyLock<dreamvm_nif::__private::Atom> =
                        ::std::sync::LazyLock::new(|| dreamvm_nif::__private::known_atom(#tag));
                    __context.atom((*__TAG).clone())
                }
            }),
            Fields::Unnamed(fields) => {
                let bindings = (0..fields.unnamed.len())
                    .map(|index| format_ident!("__field_{index}"))
                    .collect::<Vec<_>>();
                let values = bindings
                    .iter()
                    .map(|binding| quote!(dreamvm_nif::Encode::encode(#binding, __context)?));
                arms.push(quote! {
                    Self::#ident(#(#bindings),*) => {
                        static __TAG: ::std::sync::LazyLock<dreamvm_nif::__private::Atom> =
                            ::std::sync::LazyLock::new(|| dreamvm_nif::__private::known_atom(#tag));
                        let __tag = __context.atom((*__TAG).clone())?;
                        let __fields = [__tag, #(#values),*];
                        __context.tuple(&__fields)
                    }
                });
            }
            Fields::Named(fields) if attrs.tuple => {
                let bindings = fields
                    .named
                    .iter()
                    .map(|field| field.ident.as_ref().expect("named field"))
                    .collect::<Vec<_>>();
                let values = bindings
                    .iter()
                    .map(|binding| quote!(dreamvm_nif::Encode::encode(#binding, __context)?));
                arms.push(quote! {
                    Self::#ident { #(#bindings),* } => {
                        static __TAG: ::std::sync::LazyLock<dreamvm_nif::__private::Atom> =
                            ::std::sync::LazyLock::new(|| dreamvm_nif::__private::known_atom(#tag));
                        let __tag = __context.atom((*__TAG).clone())?;
                        let __fields = [__tag, #(#values),*];
                        __context.tuple(&__fields)
                    }
                });
            }
            Fields::Named(fields) => {
                validate_unique_map_fields(&fields.named)?;
                let bindings = fields
                    .named
                    .iter()
                    .map(|field| field.ident.as_ref().expect("named field"))
                    .collect::<Vec<_>>();
                let mut field_entries = Vec::new();
                for field in &fields.named {
                    let field_id = field.ident.as_ref().expect("named field");
                    let field_attrs = parse_term_attrs(&field.attrs)?;
                    let key = match field_attrs.rename {
                        Some(rename) => rename,
                        None => checked_wire_name(field_id)?,
                    };
                    field_entries.push((key, field, quote!(#field_id)));
                }
                field_entries.sort_by(|left, right| left.0.cmp(&right.0));
                let pushes = field_entries
                    .into_iter()
                    .map(|(key, field, value)| selected_map_pair_push(field, &key, value))
                    .collect::<Vec<_>>();
                arms.push(quote! {
                    Self::#ident { #(#bindings),* } => {
                        let mut __pairs = ::std::vec::Vec::new();
                        #(#pushes)*
                        let __payload = __context.ordered_atom_map(&__pairs)?;
                        static __TAG: ::std::sync::LazyLock<dreamvm_nif::__private::Atom> =
                            ::std::sync::LazyLock::new(|| dreamvm_nif::__private::known_atom(#tag));
                        let __tag = __context.atom((*__TAG).clone())?;
                        __context.tuple(&[__tag, __payload])
                    }
                });
            }
        }
    }
    Ok(quote!(match self { #(#arms)* }))
}

// #[derive(Decode)]
// ===========================================================================

/// Derive `dreamvm_nif::Decode` for an owned Rust value.
#[proc_macro_derive(Decode, attributes(term))]
pub fn derive_decode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_decode(input, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[allow(non_snake_case)]
#[proc_macro_derive(NativeDecode, attributes(term))]
pub fn derive_native_decode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_decode(input, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_decode(input: DeriveInput, target: ExpansionTarget) -> syn::Result<TokenStream2> {
    validate_term_attribute_locations(&input)?;
    let ident = &input.ident;
    let container = parse_term_attrs(&input.attrs)?;
    let nif_path = sdk_component_path(SdkComponent::Nif, target);
    let mut generics = input.generics.clone();
    bound_codec_fields(
        &mut generics,
        &input.data,
        ident,
        &quote!(dreamvm_nif::Decode),
        true,
    )?;
    let (impl_generics, _, where_clause) = generics.split_for_impl();
    let (_, ty_generics, _) = input.generics.split_for_impl();
    let implementation = match &input.data {
        Data::Struct(data) if is_tuple_shaped(&container, &data.fields) => {
            selected_decode_tuple_struct_impl(
                &container,
                ident,
                &input.vis,
                &data.fields,
                quote!(#impl_generics),
                quote!(#ty_generics),
                quote!(#where_clause),
            )?
        }
        Data::Struct(data) => selected_decode_map_struct_impl(
            ident,
            &input.vis,
            &data.fields,
            quote!(#impl_generics),
            quote!(#ty_generics),
            quote!(#where_clause),
            quote!(),
        )?,
        Data::Enum(data) => selected_decode_enum_impl(
            data,
            ident,
            &input.vis,
            quote!(#impl_generics),
            quote!(#ty_generics),
            quote!(#where_clause),
        )?,
        Data::Union(_) => {
            return Err(syn::Error::new(
                input.span(),
                "Decode cannot be derived for unions",
            ));
        }
    };
    Ok(quote! {
        const _: () = {
            #[allow(unused_imports)]
            use #nif_path as dreamvm_nif;
            #implementation
        };
    })
}

fn rebind_selected_payload_self(tokens: TokenStream2, enclosing: &TokenStream2) -> TokenStream2 {
    tokens
        .into_iter()
        .flat_map(|token| match token {
            proc_macro2::TokenTree::Ident(ident) if ident == "Self" => enclosing.clone(),
            proc_macro2::TokenTree::Group(group) => {
                let mut rebound = proc_macro2::Group::new(
                    group.delimiter(),
                    rebind_selected_payload_self(group.stream(), enclosing),
                );
                rebound.set_span(group.span());
                TokenStream2::from(proc_macro2::TokenTree::Group(rebound))
            }
            other => TokenStream2::from(other),
        })
        .collect()
}

fn selected_decode_enum_impl(
    data: &syn::DataEnum,
    ident: &Ident,
    visibility: &Visibility,
    impl_generics: TokenStream2,
    ty_generics: TokenStream2,
    where_clause: TokenStream2,
) -> syn::Result<TokenStream2> {
    validate_unique_variant_tags(&data.variants)?;
    let state_ident = format_ident!("__DreamvmEnumDecodeStateFor{}", ident);
    let mut payload_definitions = Vec::new();
    let mut state_variants = Vec::new();
    let mut atom_arms = Vec::new();
    let mut tuple_arms = Vec::new();
    let mut resume_arms = Vec::new();
    let mut accepted = Vec::new();

    for variant in &data.variants {
        let variant_ident = &variant.ident;
        let attrs = parse_term_attrs(&variant.attrs)?;
        let tag = match attrs.rename {
            Some(rename) => rename,
            None => checked_wire_name(variant_ident)?,
        };
        accepted.push(tag.clone());
        match &variant.fields {
            Fields::Unit => {
                atom_arms.push(quote! {
                    #tag => {
                        __cursor.consume();
                        *__state = #state_ident::Terminal;
                        return dreamvm_nif::DecodeProgress::Ready {
                            value: Self::#variant_ident,
                            work_charged: __work_charged + 1,
                        };
                    }
                });
            }
            Fields::Unnamed(fields) => {
                let field_types = fields
                    .unnamed
                    .iter()
                    .map(|field| &field.ty)
                    .collect::<Vec<_>>();
                let tuple_type = quote!((#(#field_types,)*));
                let bindings = (0..field_types.len())
                    .map(|index| format_ident!("__field_{index}"))
                    .collect::<Vec<_>>();
                state_variants.push(
                    quote!(#variant_ident(<#tuple_type as dreamvm_nif::DecodeTupleFields>::State),),
                );
                let expected = field_types.len() + 1;
                tuple_arms.push(quote! {
                    #tag => {
                        if *__arity != #expected {
                            return dreamvm_nif::DecodeProgress::Failed {
                                error: dreamvm_nif::ConvError::wrong_type(
                                    concat!("tuple tagged ", #tag),
                                    "tuple with different arity",
                                ),
                                work_charged: __work_charged + 1,
                            };
                        }
                        __cursor.consume();
                        *__state = #state_ident::#variant_ident(
                            <#tuple_type as dreamvm_nif::DecodeTupleFields>::begin_tuple_fields(),
                        );
                        __work_charged += 1;
                        continue;
                    }
                });
                resume_arms.push(quote! {
                    #state_ident::#variant_ident(__child) => {
                        return <#tuple_type as dreamvm_nif::DecodeTupleFields>::resume_tuple_fields(
                            __child,
                            __cursor,
                            __work_budget - __work_charged,
                        )
                        .with_work_offset(__work_charged)
                        .and_then_ready(|(#(#bindings,)*), work_charged| {
                            dreamvm_nif::DecodeProgress::Ready {
                                value: Self::#variant_ident(#(#bindings),*),
                                work_charged,
                            }
                        })
                    }
                });
            }
            Fields::Named(fields) if attrs.tuple => {
                let field_types = fields
                    .named
                    .iter()
                    .map(|field| &field.ty)
                    .collect::<Vec<_>>();
                let field_names = fields
                    .named
                    .iter()
                    .map(|field| field.ident.as_ref().expect("named enum field"))
                    .collect::<Vec<_>>();
                let bindings = (0..field_types.len())
                    .map(|index| format_ident!("__field_{index}"))
                    .collect::<Vec<_>>();
                let tuple_type = quote!((#(#field_types,)*));
                state_variants.push(
                    quote!(#variant_ident(<#tuple_type as dreamvm_nif::DecodeTupleFields>::State),),
                );
                let expected = field_types.len() + 1;
                tuple_arms.push(quote! {
                    #tag => {
                        if *__arity != #expected {
                            return dreamvm_nif::DecodeProgress::Failed {
                                error: dreamvm_nif::ConvError::wrong_type(
                                    concat!("tuple tagged ", #tag),
                                    "tuple with different arity",
                                ),
                                work_charged: __work_charged + 1,
                            };
                        }
                        __cursor.consume();
                        *__state = #state_ident::#variant_ident(
                            <#tuple_type as dreamvm_nif::DecodeTupleFields>::begin_tuple_fields(),
                        );
                        __work_charged += 1;
                        continue;
                    }
                });
                resume_arms.push(quote! {
                    #state_ident::#variant_ident(__child) => {
                        return <#tuple_type as dreamvm_nif::DecodeTupleFields>::resume_tuple_fields(
                            __child,
                            __cursor,
                            __work_budget - __work_charged,
                        )
                        .with_work_offset(__work_charged)
                        .and_then_ready(|(#(#bindings,)*), work_charged| {
                            dreamvm_nif::DecodeProgress::Ready {
                                value: Self::#variant_ident { #(#field_names: #bindings),* },
                                work_charged,
                            }
                        })
                    }
                });
            }
            Fields::Named(fields) => {
                let payload_ident = format_ident!("__DreamvmPayload{}{}", ident, variant_ident);
                let mut payload_fields = variant.fields.clone();
                for field in &mut payload_fields {
                    let ty = &field.ty;
                    field.ty = syn::parse2(rebind_selected_payload_self(
                        quote!(#ty),
                        &quote!(#ident #ty_generics),
                    ))?;
                }
                let field_names = fields
                    .named
                    .iter()
                    .map(|field| field.ident.as_ref().expect("named enum field"))
                    .collect::<Vec<_>>();
                let syn::Fields::Named(payload_named) = &payload_fields else {
                    unreachable!("named enum variant payload remains named")
                };
                let payload_names = payload_named
                    .named
                    .iter()
                    .map(|field| field.ident.as_ref().expect("named payload field"))
                    .collect::<Vec<_>>();
                let field_types = payload_named
                    .named
                    .iter()
                    .map(|field| &field.ty)
                    .collect::<Vec<_>>();
                let payload_impl = selected_decode_map_struct_impl(
                    &payload_ident,
                    visibility,
                    &payload_fields,
                    impl_generics.clone(),
                    ty_generics.clone(),
                    where_clause.clone(),
                    quote!(__enum_marker: ::core::marker::PhantomData,),
                )?;
                payload_definitions.push(quote! {
                    #[doc(hidden)]
                    #visibility struct #payload_ident #impl_generics #where_clause {
                        #(#payload_names: #field_types,)*
                        __enum_marker: ::core::marker::PhantomData<fn() -> #ident #ty_generics>,
                    }
                    #payload_impl
                });
                let payload_tuple = quote!((#payload_ident #ty_generics,));
                state_variants.push(quote!(#variant_ident(<#payload_tuple as dreamvm_nif::DecodeTupleFields>::State),));
                tuple_arms.push(quote! {
                    #tag => {
                        if *__arity != 2 {
                            return dreamvm_nif::DecodeProgress::Failed {
                                error: dreamvm_nif::ConvError::wrong_type(
                                    concat!("tuple tagged ", #tag),
                                    "tuple with different arity",
                                ),
                                work_charged: __work_charged + 1,
                            };
                        }
                        __cursor.consume();
                        *__state = #state_ident::#variant_ident(
                            <#payload_tuple as dreamvm_nif::DecodeTupleFields>::begin_tuple_fields(),
                        );
                        __work_charged += 1;
                        continue;
                    }
                });
                resume_arms.push(quote! {
                    #state_ident::#variant_ident(__child) => {
                        return <#payload_tuple as dreamvm_nif::DecodeTupleFields>::resume_tuple_fields(
                            __child,
                            __cursor,
                            __work_budget - __work_charged,
                        )
                        .with_work_offset(__work_charged)
                        .and_then_ready(|(__payload,), work_charged| {
                            dreamvm_nif::DecodeProgress::Ready {
                                value: Self::#variant_ident { #(#field_names: __payload.#field_names),* },
                                work_charged,
                            }
                        })
                    }
                });
            }
        }
    }

    Ok(quote! {
        #(#payload_definitions)*
        #[doc(hidden)]
        #visibility enum #state_ident #impl_generics #where_clause {
            Start,
            TupleTag(usize),
            Terminal,
            #(#state_variants)*
        }

        impl #impl_generics dreamvm_nif::Decode for #ident #ty_generics #where_clause {
            type State = #state_ident #ty_generics;

            fn begin_decode() -> Self::State { #state_ident::Start }

            fn resume_decode(
                __state: &mut Self::State,
                __cursor: &mut dreamvm_nif::DecodeCursor,
                __work_budget: usize,
            ) -> dreamvm_nif::DecodeProgress<Self> {
                let mut __work_charged = 0usize;
                while __work_charged < __work_budget {
                    match __state {
                        #state_ident::Start => {
                            let __pull = __cursor.next(false);
                            match __pull {
                                dreamvm_nif::DecodeCursorProgress::Value { .. } => {}
                                dreamvm_nif::DecodeCursorProgress::Pending { work_charged } => return dreamvm_nif::DecodeProgress::Pending { work_charged: __work_charged + work_charged },
                                dreamvm_nif::DecodeCursorProgress::NeedCapacity { work_charged, required } => return dreamvm_nif::DecodeProgress::NeedCursorCapacity { work_charged: __work_charged + work_charged, required },
                                dreamvm_nif::DecodeCursorProgress::Failed { rejection, work_charged } => return dreamvm_nif::DecodeProgress::Rejected { rejection, work_charged: __work_charged + work_charged },
                                dreamvm_nif::DecodeCursorProgress::Ready { work_charged } => return dreamvm_nif::DecodeProgress::Rejected { rejection: dreamvm_nif::OwnedDecodeRejection::Projection, work_charged: __work_charged + work_charged },
                            }
                            let __event = __cursor.current().expect("enum root event").event();
                            match __event {
                                dreamvm_nif::DecodeEvent::Atom(__tag) => {
                                    let __tag_name = __tag.as_str().to_owned();
                                    match __tag_name.as_str() {
                                    #(#atom_arms)*
                                    _ => {
                                        __cursor.consume();
                                        return dreamvm_nif::DecodeProgress::Failed {
                                            error: dreamvm_nif::ConvError::wrong_type(
                                                concat!("one of variants: ", #(#accepted, ", ",)*),
                                                "unknown variant",
                                            ),
                                            work_charged: __work_charged + 1,
                                        };
                                    }
                                    }
                                }
                                dreamvm_nif::DecodeEvent::BeginTuple { arity } => {
                                    let __arity = *arity;
                                    __cursor.consume();
                                    *__state = #state_ident::TupleTag(__arity);
                                    __work_charged += 1;
                                }
                                other => {
                                    let __observed = match other {
                                        dreamvm_nif::DecodeEvent::Resource => "resource",
                                        dreamvm_nif::DecodeEvent::Small(_) => "integer",
                                        dreamvm_nif::DecodeEvent::Nil => "nil",
                                        dreamvm_nif::DecodeEvent::Float(_) => "float",
                                        dreamvm_nif::DecodeEvent::BeginBinary { .. } => "binary",
                                        dreamvm_nif::DecodeEvent::BeginCons => "list",
                                        dreamvm_nif::DecodeEvent::BeginMap { .. } => "map",
                                        dreamvm_nif::DecodeEvent::BeginFun(_) => "fun",
                                        dreamvm_nif::DecodeEvent::Pid(_) => "pid",
                                        dreamvm_nif::DecodeEvent::Port(_) => "port",
                                        dreamvm_nif::DecodeEvent::Reference(_) => "reference",
                                        _ => "other term",
                                    };
                                    __cursor.consume();
                                    return dreamvm_nif::DecodeProgress::Failed {
                                        error: dreamvm_nif::ConvError::wrong_type("enum atom or tagged tuple", __observed),
                                        work_charged: __work_charged + 1,
                                    };
                                }
                            }
                        }
                        #state_ident::TupleTag(__arity) => {
                            let __pull = __cursor.next(false);
                            match __pull {
                                dreamvm_nif::DecodeCursorProgress::Value { .. } => {}
                                dreamvm_nif::DecodeCursorProgress::Pending { work_charged } => return dreamvm_nif::DecodeProgress::Pending { work_charged: __work_charged + work_charged },
                                dreamvm_nif::DecodeCursorProgress::NeedCapacity { work_charged, required } => return dreamvm_nif::DecodeProgress::NeedCursorCapacity { work_charged: __work_charged + work_charged, required },
                                dreamvm_nif::DecodeCursorProgress::Failed { rejection, work_charged } => return dreamvm_nif::DecodeProgress::Rejected { rejection, work_charged: __work_charged + work_charged },
                                dreamvm_nif::DecodeCursorProgress::Ready { work_charged } => return dreamvm_nif::DecodeProgress::Rejected { rejection: dreamvm_nif::OwnedDecodeRejection::Projection, work_charged: __work_charged + work_charged },
                            }
                            let __event = __cursor.current().expect("enum tag event").event();
                            let dreamvm_nif::DecodeEvent::Atom(__tag) = __event else {
                                __cursor.consume();
                                return dreamvm_nif::DecodeProgress::Failed {
                                    error: dreamvm_nif::ConvError::wrong_type("enum tuple atom tag", "non-atom tag"),
                                    work_charged: __work_charged + 1,
                                };
                            };
                            let __tag_name = __tag.as_str().to_owned();
                            match __tag_name.as_str() {
                                #(#tuple_arms)*
                                _ => {
                                    __cursor.consume();
                                    return dreamvm_nif::DecodeProgress::Failed {
                                        error: dreamvm_nif::ConvError::wrong_type(
                                            concat!("one of variants: ", #(#accepted, ", ",)*),
                                            "unknown tuple tag",
                                        ),
                                        work_charged: __work_charged + 1,
                                    };
                                }
                            }
                        }
                        #(#resume_arms)*
                        #state_ident::Terminal => return dreamvm_nif::DecodeProgress::Pending { work_charged: __work_charged },
                    }
                }
                dreamvm_nif::DecodeProgress::Pending { work_charged: __work_charged }
            }
        }
    })
}

fn selected_decode_tuple_struct_impl(
    container: &TermAttrs,
    ident: &Ident,
    visibility: &Visibility,
    fields: &Fields,
    impl_generics: TokenStream2,
    ty_generics: TokenStream2,
    where_clause: TokenStream2,
) -> syn::Result<TokenStream2> {
    let tag = match &container.tag {
        Some(tag) => tag.clone(),
        None => checked_wire_name(ident)?,
    };
    let state_ident = format_ident!(
        "__DreamvmTupleStructDecodeStateFor{}",
        ident.to_string().trim_start_matches('_'),
    );
    let field_types = fields.iter().map(|field| &field.ty).collect::<Vec<_>>();
    let tuple_type =
        rebind_selected_payload_self(quote!((#(#field_types,)*)), &quote!(#ident #ty_generics));
    let expected_arity = field_types.len() + 1;
    let value_bindings = (0..fields.len())
        .map(|index| format_ident!("__value_{index}"))
        .collect::<Vec<_>>();
    let constructor = match fields {
        Fields::Named(named) => {
            let fields = named
                .named
                .iter()
                .zip(&value_bindings)
                .map(|(field, value)| {
                    let name = field.ident.as_ref().expect("named field");
                    quote!(#name: #value)
                });
            quote!(Self { #(#fields),* })
        }
        Fields::Unnamed(_) => quote!(Self(#(#value_bindings),*)),
        Fields::Unit => quote!(Self),
    };
    Ok(quote! {
        #[doc(hidden)]
        #visibility enum #state_ident #impl_generics #where_clause {
            Start,
            TupleTag(usize),
            Payload(<#tuple_type as dreamvm_nif::DecodeTupleFields>::State),
        }

        impl #impl_generics dreamvm_nif::Decode for #ident #ty_generics #where_clause {
            type State = #state_ident #ty_generics;

            fn begin_decode() -> Self::State {
                #state_ident::Start
            }

            fn resume_decode(
                __state: &mut Self::State,
                __cursor: &mut dreamvm_nif::DecodeCursor,
                __work_budget: usize,
            ) -> dreamvm_nif::DecodeProgress<Self> {
                let mut __work_charged = 0usize;
                while __work_charged < __work_budget {
                    match __state {
                        #state_ident::Start => {
                            match __cursor.next(false) {
                                dreamvm_nif::DecodeCursorProgress::Value { .. } => {}
                                dreamvm_nif::DecodeCursorProgress::Pending { work_charged } => {
                                    return dreamvm_nif::DecodeProgress::Pending {
                                        work_charged: __work_charged + work_charged,
                                    };
                                }
                                dreamvm_nif::DecodeCursorProgress::NeedCapacity {
                                    work_charged,
                                    required,
                                } => {
                                    return dreamvm_nif::DecodeProgress::NeedCursorCapacity {
                                        work_charged: __work_charged + work_charged,
                                        required,
                                    };
                                }
                                dreamvm_nif::DecodeCursorProgress::Failed {
                                    rejection,
                                    work_charged,
                                } => {
                                    return dreamvm_nif::DecodeProgress::Rejected {
                                        rejection,
                                        work_charged: __work_charged + work_charged,
                                    };
                                }
                                dreamvm_nif::DecodeCursorProgress::Ready { work_charged } => {
                                    return dreamvm_nif::DecodeProgress::Rejected {
                                        rejection: dreamvm_nif::OwnedDecodeRejection::Projection,
                                        work_charged: __work_charged + work_charged,
                                    };
                                }
                            }
                            let __event = __cursor.current().expect("tuple struct root event").event();
                            match __event {
                                dreamvm_nif::DecodeEvent::BeginTuple { arity } => {
                                    let __arity = *arity;
                                    __cursor.consume();
                                    *__state = #state_ident::TupleTag(__arity);
                                    __work_charged += 1;
                                }
                                other => {
                                    let __observed = match other {
                                        dreamvm_nif::DecodeEvent::Resource => "resource",
                                        dreamvm_nif::DecodeEvent::Small(_) => "integer",
                                        dreamvm_nif::DecodeEvent::Nil => "nil",
                                        dreamvm_nif::DecodeEvent::Float(_) => "float",
                                        dreamvm_nif::DecodeEvent::BeginBinary { .. } => "binary",
                                        dreamvm_nif::DecodeEvent::BeginCons => "list",
                                        dreamvm_nif::DecodeEvent::BeginMap { .. } => "map",
                                        dreamvm_nif::DecodeEvent::BeginFun(_) => "fun",
                                        dreamvm_nif::DecodeEvent::Atom(_) => "atom",
                                        dreamvm_nif::DecodeEvent::Pid(_) => "pid",
                                        dreamvm_nif::DecodeEvent::Port(_) => "port",
                                        dreamvm_nif::DecodeEvent::Reference(_) => "reference",
                                        _ => "other term",
                                    };
                                    __cursor.consume();
                                    return dreamvm_nif::DecodeProgress::Failed {
                                        error: dreamvm_nif::ConvError::wrong_type(
                                            concat!("tuple tagged ", #tag),
                                            __observed,
                                        ),
                                        work_charged: __work_charged + 1,
                                    };
                                }
                            }
                        }
                        #state_ident::TupleTag(__arity) => {
                            if *__arity != #expected_arity {
                                return dreamvm_nif::DecodeProgress::Failed {
                                    error: dreamvm_nif::ConvError::wrong_type(
                                        concat!("tuple tagged ", #tag),
                                        "tuple with different arity",
                                    ),
                                    work_charged: __work_charged,
                                };
                            }
                            match __cursor.next(false) {
                                dreamvm_nif::DecodeCursorProgress::Value { .. } => {}
                                dreamvm_nif::DecodeCursorProgress::Pending { work_charged } => {
                                    return dreamvm_nif::DecodeProgress::Pending {
                                        work_charged: __work_charged + work_charged,
                                    };
                                }
                                dreamvm_nif::DecodeCursorProgress::NeedCapacity {
                                    work_charged,
                                    required,
                                } => {
                                    return dreamvm_nif::DecodeProgress::NeedCursorCapacity {
                                        work_charged: __work_charged + work_charged,
                                        required,
                                    };
                                }
                                dreamvm_nif::DecodeCursorProgress::Failed {
                                    rejection,
                                    work_charged,
                                } => {
                                    return dreamvm_nif::DecodeProgress::Rejected {
                                        rejection,
                                        work_charged: __work_charged + work_charged,
                                    };
                                }
                                dreamvm_nif::DecodeCursorProgress::Ready { work_charged } => {
                                    return dreamvm_nif::DecodeProgress::Rejected {
                                        rejection: dreamvm_nif::OwnedDecodeRejection::Projection,
                                        work_charged: __work_charged + work_charged,
                                    };
                                }
                            }
                            let __event = __cursor.current().expect("tuple struct tag event").event();
                            let dreamvm_nif::DecodeEvent::Atom(__tag) = __event else {
                                __cursor.consume();
                                return dreamvm_nif::DecodeProgress::Failed {
                                    error: dreamvm_nif::ConvError::wrong_type(
                                        "tuple atom tag",
                                        "non-atom tag",
                                    ),
                                    work_charged: __work_charged + 1,
                                };
                            };
                            if __tag.as_str() != #tag {
                                __cursor.consume();
                                return dreamvm_nif::DecodeProgress::Failed {
                                    error: dreamvm_nif::ConvError::wrong_type(
                                        concat!("tuple tagged ", #tag),
                                        "different tuple tag",
                                    ),
                                    work_charged: __work_charged + 1,
                                };
                            }
                            __cursor.consume();
                            *__state = #state_ident::Payload(
                                <#tuple_type as dreamvm_nif::DecodeTupleFields>::begin_tuple_fields(),
                            );
                            __work_charged += 1;
                        }
                        #state_ident::Payload(__payload) => {
                            return <#tuple_type as dreamvm_nif::DecodeTupleFields>::resume_tuple_fields(
                                __payload,
                                __cursor,
                                __work_budget - __work_charged,
                            )
                            .with_work_offset(__work_charged)
                            .and_then_ready(|(#(#value_bindings,)*), work_charged| {
                                dreamvm_nif::DecodeProgress::Ready {
                                    value: #constructor,
                                    work_charged,
                                }
                            });
                        }
                    }
                }
                dreamvm_nif::DecodeProgress::Pending {
                    work_charged: __work_charged,
                }
            }
        }
    })
}

fn selected_decode_map_struct_impl(
    ident: &Ident,
    visibility: &Visibility,
    fields: &Fields,
    impl_generics: TokenStream2,
    ty_generics: TokenStream2,
    where_clause: TokenStream2,
    extra_value_fields: TokenStream2,
) -> syn::Result<TokenStream2> {
    let Fields::Named(named) = fields else {
        unreachable!("map-shaped structs always have named fields")
    };
    validate_unique_map_fields(&named.named)?;
    let state_ident = format_ident!(
        "__DreamvmMapDecodeStateFor{}",
        ident.to_string().trim_start_matches('_'),
    );
    let field_count = named.named.len();
    let mut wire_names = Vec::new();
    let mut field_types = Vec::new();
    let mut field_idents = Vec::new();
    let mut field_steps = Vec::new();
    let mut missing_steps = Vec::new();

    for (index, field) in named.named.iter().enumerate() {
        let tuple_index = syn::Index::from(index);
        let field_ident = field.ident.as_ref().expect("named field");
        let attrs = parse_term_attrs(&field.attrs)?;
        let wire_name = match attrs.rename {
            Some(rename) => rename,
            None => checked_wire_name(field_ident)?,
        };
        let optional = option_inner(&field.ty).is_some();
        let field_ty = field.ty.clone();
        wire_names.push(wire_name.clone());
        field_types.push(field_ty.clone());
        field_idents.push(field_ident.clone());

        if optional {
            missing_steps.push(quote! {
                if __state.values.#tuple_index.is_none() {
                    __state.values.#tuple_index = ::core::option::Option::Some(
                        ::core::option::Option::None,
                    );
                }
            });
        } else if attrs.default {
            missing_steps.push(quote! {
                if __state.values.#tuple_index.is_none() {
                    __state.values.#tuple_index = ::core::option::Option::Some(
                        ::core::default::Default::default(),
                    );
                }
            });
        } else {
            missing_steps.push(quote! {
                if __state.values.#tuple_index.is_none() {
                    return dreamvm_nif::DecodeProgress::Failed {
                        error: dreamvm_nif::ConvError::wrong_type(
                            concat!("map field ", #wire_name),
                            "missing key",
                        ),
                        work_charged: __work_charged,
                    };
                }
            });
        }

        field_steps.push(quote! {
            if __state.active == ::core::option::Option::Some(#index) {
                if __state.states.#tuple_index.is_none() {
                    __state.states.#tuple_index = ::core::option::Option::Some(
                        <#field_ty as dreamvm_nif::Decode>::begin_decode(),
                    );
                }
                let __remaining = __work_budget - __work_charged;
                match <#field_ty as dreamvm_nif::Decode>::resume_decode(
                    __state.states.#tuple_index.as_mut().expect("selected map field state"),
                    __cursor,
                    __remaining,
                )
                .into_ready_or::<Self>(__work_charged)
                {
                    ::core::result::Result::Ok((value, work_charged)) => {
                        __work_charged = work_charged;
                        __state.values.#tuple_index = ::core::option::Option::Some(value);
                        __state.states.#tuple_index = ::core::option::Option::None;
                        __state.active = ::core::option::Option::None;
                        __state.map.finish_value();
                        continue;
                    }
                    ::core::result::Result::Err(progress) => return progress,
                }
            }
        });
    }

    let scan_arms = wire_names
        .iter()
        .enumerate()
        .map(|(index, wire_name)| quote!(#wire_name => ::core::option::Option::Some(#index),));
    let value_fields = field_idents.iter().enumerate().map(|(index, field_ident)| {
        let tuple_index = syn::Index::from(index);
        quote!(#field_ident: __state.values.#tuple_index.take().expect("decoded map field"))
    });
    let state_tuple = if field_count == 0 {
        quote!(())
    } else {
        quote!((#(::core::option::Option<<#field_types as dreamvm_nif::Decode>::State>,)*))
    };
    let value_tuple = if field_count == 0 {
        quote!(())
    } else {
        quote!((#(::core::option::Option<#field_types>,)*))
    };
    let state_init = if field_count == 0 {
        quote!(())
    } else {
        quote!((#(::core::option::Option::<
            <#field_types as dreamvm_nif::Decode>::State
        >::None,)*))
    };
    let value_init = if field_count == 0 {
        quote!(())
    } else {
        quote!((#(::core::option::Option::<#field_types>::None,)*))
    };

    Ok(quote! {
        #[doc(hidden)]
        #visibility struct #state_ident #impl_generics #where_clause {
            marker: ::core::marker::PhantomData<fn() -> #ident #ty_generics>,
            map: dreamvm_nif::DecodeMapFieldCursor,
            active: ::core::option::Option<usize>,
            skip: ::core::option::Option<dreamvm_nif::DecodeSkipState>,
            seen: [bool; #field_count],
            states: #state_tuple,
            values: #value_tuple,
        }

        impl #impl_generics dreamvm_nif::Decode for #ident #ty_generics #where_clause {
            type State = #state_ident #ty_generics;

            fn begin_decode() -> Self::State {
                #state_ident {
                    marker: ::core::marker::PhantomData,
                    map: dreamvm_nif::DecodeMapFieldCursor::default(),
                    active: ::core::option::Option::None,
                    skip: ::core::option::Option::None,
                    seen: [false; #field_count],
                    states: #state_init,
                    values: #value_init,
                }
            }

            fn resume_decode(
                __state: &mut Self::State,
                __cursor: &mut dreamvm_nif::DecodeCursor,
                __work_budget: usize,
            ) -> dreamvm_nif::DecodeProgress<Self> {
                let mut __work_charged = 0usize;
                while __work_charged < __work_budget {
                    #(#field_steps)*

                    if __state.active == ::core::option::Option::Some(#field_count) {
                        if __state.skip.is_none() {
                            __state.skip = ::core::option::Option::Some(
                                dreamvm_nif::DecodeSkipState::default(),
                            );
                        }
                        match __cursor.skip_value(
                            __state.skip.as_mut().expect("unknown map value skip state"),
                            __work_budget - __work_charged,
                        ) {
                            dreamvm_nif::DecodeCursorProgress::Ready { work_charged } => {
                                __work_charged += work_charged;
                                __state.skip = ::core::option::Option::None;
                                __state.active = ::core::option::Option::None;
                                __state.map.finish_value();
                                continue;
                            }
                            dreamvm_nif::DecodeCursorProgress::Pending { work_charged } => {
                                return dreamvm_nif::DecodeProgress::Pending {
                                    work_charged: __work_charged + work_charged,
                                };
                            }
                            dreamvm_nif::DecodeCursorProgress::NeedCapacity { work_charged, required } => {
                                return dreamvm_nif::DecodeProgress::NeedCursorCapacity {
                                    work_charged: __work_charged + work_charged,
                                    required,
                                };
                            }
                            dreamvm_nif::DecodeCursorProgress::Failed { rejection, work_charged } => {
                                return dreamvm_nif::DecodeProgress::Rejected {
                                    rejection,
                                    work_charged: __work_charged + work_charged,
                                };
                            }
                            dreamvm_nif::DecodeCursorProgress::Value { .. } => unreachable!("skip consumes its value"),
                        }
                    }

                    match __state.map.next_key(
                        __cursor,
                        __work_budget - __work_charged,
                    ) {
                        dreamvm_nif::DecodeMapFieldProgress::Key { atom, work_charged } => {
                            __work_charged += work_charged;
                            let __field = match atom.as_str() {
                                #(#scan_arms)*
                                _ => ::core::option::Option::None,
                            };
                            match __field {
                                ::core::option::Option::None => {
                                    __state.active = ::core::option::Option::Some(#field_count);
                                }
                                ::core::option::Option::Some(__index) => {
                                    if __state.seen[__index] {
                                        __state.active = ::core::option::Option::Some(#field_count + 1);
                                    } else {
                                        __state.seen[__index] = true;
                                        __state.active = ::core::option::Option::Some(__index);
                                    }
                                }
                            }
                            if __state.active == ::core::option::Option::Some(#field_count + 1) {
                                return dreamvm_nif::DecodeProgress::Failed {
                                    error: dreamvm_nif::ConvError::wrong_type(
                                        "unique map keys",
                                        "duplicate field key",
                                    ),
                                    work_charged: __work_charged,
                                };
                            }
                        }
                        dreamvm_nif::DecodeMapFieldProgress::Ready { work_charged } => {
                            __work_charged += work_charged;
                            #(#missing_steps)*
                            return dreamvm_nif::DecodeProgress::Ready {
                                value: Self { #(#value_fields,)* #extra_value_fields },
                                work_charged: __work_charged,
                            };
                        }
                        dreamvm_nif::DecodeMapFieldProgress::Pending { work_charged } => {
                            return dreamvm_nif::DecodeProgress::Pending {
                                work_charged: __work_charged + work_charged,
                            };
                        }
                        dreamvm_nif::DecodeMapFieldProgress::NeedCapacity { work_charged, required } => {
                            return dreamvm_nif::DecodeProgress::NeedCursorCapacity {
                                work_charged: __work_charged + work_charged,
                                required,
                            };
                        }
                        dreamvm_nif::DecodeMapFieldProgress::Failed { error, work_charged } => {
                            return dreamvm_nif::DecodeProgress::Failed {
                                error,
                                work_charged: __work_charged + work_charged,
                            };
                        }
                        dreamvm_nif::DecodeMapFieldProgress::Rejected { rejection, work_charged } => {
                            return dreamvm_nif::DecodeProgress::Rejected {
                                rejection,
                                work_charged: __work_charged + work_charged,
                            };
                        }
                    }
                }
                dreamvm_nif::DecodeProgress::Pending {
                    work_charged: __work_charged,
                }
            }
        }
    })
}

// #[derive(Request)] + #[reply(Type)] -- the typed-request marker.
// ===========================================================================

/// Derive `dreamvm_messaging::Request`: mark a type as a typed synchronous
/// request whose reply is the `#[reply(Type)]` type.
///
/// ```ignore
/// #[derive(Encode)]
/// #[reply(Pong)]
/// struct Ping { seq: u32 }
/// // expands to: impl Request for Ping { type Reply = Pong; }
/// ```
///
/// `Request` itself requires `Self: Encode` and `Reply: Encode + Decode`; those
/// bounds are the author's own derives, and this macro only writes the
/// associated-type binding. Generated code resolves through `dreamvm-native`
/// when the derive comes from the SDK facade, or through `dreamvm-messaging`
/// for callers using the component crate directly.
#[proc_macro_derive(Request, attributes(reply))]
pub fn derive_request(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_request(input, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[allow(non_snake_case)]
#[proc_macro_derive(NativeRequest, attributes(reply))]
pub fn derive_native_request(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_request(input, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_request(input: DeriveInput, target: ExpansionTarget) -> syn::Result<TokenStream2> {
    let ident = &input.ident;
    let messaging_path = sdk_component_path(SdkComponent::Messaging, target);

    // Exactly one `#[reply(Type)]` names the associated reply type.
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

    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();
    Ok(quote! {
        const _: () = {
            #[allow(unused_imports)]
            use #messaging_path as dreamvm_messaging;

            impl #impl_generics dreamvm_messaging::Request for #ident #ty_generics #where_clause {
                type Reply = #reply_ty;
            }
        };
    })
}

// ===========================================================================
// #[resource] / #[resource(name = "...")]
// ===========================================================================

/// `#[resource]` / `#[resource(name = "...")]`: mark a type as a NIF resource
/// so it is counted by `dreamvm:resource_info`.
///
/// Generates the [`NifResource`] impl (the reported name, defaulting to the
/// canonical snake case of the type ident; override with `name = "..."`, plus a
/// private host-process-wide, per-type live-instance counter) and submits a
/// `ResourceTypeInfo` so the type shows up in `dreamvm:resource_info/0` even at
/// zero live instances. It does **not** touch the type definition and does
/// **not** generate owner-down behaviour: a resource that must clean up when
/// its owner exits implements the separate [`OnOwnerDown`] trait by hand (its
/// body is application logic, not boilerplate), captures a `ResourceOwner` in
/// its native call, and passes that capability to `Resource::new_owned`.
///
/// The resource name is an observability label, not Rust type identity. If
/// separately linked types use the same label, `dreamvm:resource_info` adds
/// their counts.
///
/// Generated code resolves through `dreamvm-native` when the attribute comes
/// from the SDK facade and through `dreamvm-nif` for component-crate users.
///
/// [`NifResource`]: ../dreamvm_resources/trait.NifResource.html
/// [`OnOwnerDown`]: ../dreamvm_resources/trait.OnOwnerDown.html
#[proc_macro_attribute]
pub fn resource(attr: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    let args = proc_macro2::TokenStream::from(attr);
    expand_resource(input, args, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[proc_macro_attribute]
pub fn native_resource(attr: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    let args = proc_macro2::TokenStream::from(attr);
    expand_resource(input, args, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_resource(
    input: DeriveInput,
    args: proc_macro2::TokenStream,
    target: ExpansionTarget,
) -> syn::Result<proc_macro2::TokenStream> {
    let ident = &input.ident;

    // `#[resource]` types are opaque owned state -- generics would make the
    // per-type static counter ill-defined (which monomorphization owns it?), so
    // reject them with a clear message rather than emitting broken code.
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new(
            input.generics.span(),
            "#[resource] does not support generic types; wrap the concrete state",
        ));
    }

    // Parse the optional `name = "..."`; otherwise use the canonical inferred name.
    let mut name: Option<String> = None;
    if !args.is_empty() {
        let parser = syn::meta::parser(|meta| {
            if meta.path.is_ident("name") {
                if name.is_some() {
                    return Err(meta.error("duplicate `name` option"));
                }
                name = Some(meta.value()?.parse::<syn::LitStr>()?.value());
                Ok(())
            } else {
                Err(meta.error("unknown #[resource(...)] option; expected `name = \"...\"`"))
            }
        });
        syn::parse::Parser::parse2(parser, args)?;
    }
    let name = name.unwrap_or_else(|| inferred_wire_name(ident));
    let resources_path = sdk_component_path(SdkComponent::Resources, target);

    Ok(quote! {
        // Re-emit the type unchanged.
        #input

        const _: () = {
            #[allow(unused_imports)]
            use #resources_path as dreamvm_resources;

            impl dreamvm_resources::NifResource for #ident {
                const RESOURCE_NAME: &'static str = #name;
                fn live_count() -> &'static ::std::sync::atomic::AtomicUsize {
                    static COUNT: ::std::sync::atomic::AtomicUsize =
                        ::std::sync::atomic::AtomicUsize::new(0);
                    &COUNT
                }
            }

            dreamvm_resources::inventory::submit! {
                dreamvm_resources::ResourceTypeInfo {
                    name: #name,
                    live: || dreamvm_resources::load_count(
                        <#ident as dreamvm_resources::NifResource>::live_count(),
                    ),
                }
            }
        };
    })
}

// ===========================================================================
// #[beam_module("Elixir.Mod")] + isolated or process-owned imports
// ===========================================================================
//
// Turns a body-less Rust module of signatures into typed calls into a BEAM
// MFA (`docs/reference/rust-sdk/imports.md`):
//
// - Imports ALWAYS return `Result<T, ImportError>`. The declared return type is
//   the BEAM function's success value; a Rust `Result<T, E>` declaration is
//   rejected because there is no universal BEAM business-error wire shape.
// - Module and function visibility are preserved. Documentation attributes are
//   copied to the generated module and wrappers; implementation registrations
//   stay private.
// - The body is extern-style items (body-less `fn` declarations), so it parses
//   via `ForeignItemFn` (the foreign-item machinery), not as a normal module.
// - Explicit process imports use exclusive original-process contexts; plain
//   imports use isolated evaluation. Inline imports are unavailable.

/// The attribute-macro input: `[pub] mod NAME { <ForeignItemFn>* }`.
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

/// An Elixir module (`Elixir.Foo.Bar`, each segment upper-initial) or a
/// lowercase Erlang atom (`my_mod`, `a@b`). The atoms are minted host-side, so a
/// malformed name is caught at compile time, not at the first call.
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

/// Parse isolated or process-owned imports.
fn parse_import_attr(attr: &syn::Attribute) -> syn::Result<bool> {
    let mut process = false;
    if matches!(attr.meta, syn::Meta::Path(_)) {
        return Ok(false);
    }
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("process") {
            process = true;
            Ok(())
        } else if meta.path.is_ident("inline") {
            Err(meta.error("inline imports are unavailable; use #[import(process)] with an exclusive process context, or #[import] for isolated evaluation"))
        } else {
            Err(meta.error("unknown `#[import]` option; expected `process` or no option"))
        }
    })?;
    Ok(process)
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

/// Return the imported function's success type. A declared `Result<T, E>` is
/// ambiguous at the BEAM boundary: `{:ok, value}` / `{:error, reason}` is a
/// convention, not a VM-wide contract, so callers must model such replies as a
/// concrete decodable enum instead.
fn import_return_type(ret: &ReturnType) -> syn::Result<TokenStream2> {
    match ret {
        ReturnType::Default => Ok(quote!(())),
        ReturnType::Type(_, ty) => {
            if let Type::Path(tp) = ty.as_ref()
                && let Some(seg) = tp.path.segments.last()
                && seg.ident == "Result"
            {
                return Err(syn::Error::new_spanned(
                    ty,
                    "an import cannot declare `Result<T, E>`: BEAM has no universal \
                     business-error wire shape. Declare the actual reply shape as a \
                     decodable enum or struct; DREAM adds `ImportError` for boundary \
                     failures.",
                ));
            }
            Ok(quote!(#ty))
        }
    }
}

/// Generate typed Rust calls for a BEAM module.
///
/// Each plain `#[import]` declaration generates an asynchronous function with
/// the declared name, a `<name>_blocking` function, and a `<name>_fiber`
/// function. All three take a timeout and run on an isolated BEAM process
/// through their respective host context.
/// `#[import(process)]` generates an async function for an exclusive Async or
/// service initialization context and a `_blocking` function for Thread. It
/// seals arguments before returning a future and runs under the original PID,
/// without a timeout argument. `#[import(inline)]` is unavailable.
/// Every generated function returns `Result<DeclaredType, ImportError>`.
///
/// The macro also registers every declared MFA for boot and reload validation.
/// Module and function visibility are preserved, along with rustdoc comments.
#[proc_macro_attribute]
pub fn beam_module(attr: TokenStream, item: TokenStream) -> TokenStream {
    let lit = parse_macro_input!(attr as LitStr);
    let module = parse_macro_input!(item as BeamModule);
    expand_beam_module(lit, module, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[proc_macro_attribute]
pub fn native_beam_module(attr: TokenStream, item: TokenStream) -> TokenStream {
    let lit = parse_macro_input!(attr as LitStr);
    let module = parse_macro_input!(item as BeamModule);
    expand_beam_module(lit, module, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

// Generated sources retire before the returned future captures only the sealed
// recipe. This preserves borrowed non-Send inputs and a Send execution future.
fn process_import_wrapper(
    function: &ForeignItemFn,
    registration: &Ident,
    result: &TokenStream2,
    blocking_name: &Ident,
    fiber_name: &Ident,
    prepare_name: &Ident,
) -> TokenStream2 {
    let name = &function.sig.ident;
    let visibility = &function.vis;
    let docs: Vec<_> = function
        .attrs
        .iter()
        .filter(|attr| attr.path().is_ident("doc"))
        .collect();
    let arguments: Vec<_> = function
        .sig
        .inputs
        .iter()
        .filter_map(|arg| {
            if let syn::FnArg::Typed(arg) = arg {
                Some(arg)
            } else {
                None
            }
        })
        .collect();
    let declarations: Vec<_> = arguments.iter().map(|arg| quote!(#arg)).collect();
    let patterns: Vec<_> = arguments.iter().map(|arg| &arg.pat).collect();
    let types: Vec<_> = (0..arguments.len())
        .map(|index| format_ident!("__A{index}"))
        .collect();
    let fields: Vec<_> = (0..arguments.len())
        .map(|index| format_ident!("argument_{index}"))
        .collect();
    let count = arguments.len();
    let owner = format_ident!("__ProcessArguments_{}", name.unraw());
    let generics = if types.is_empty() {
        quote!()
    } else {
        quote!(<#(#types),*>)
    };
    let encode_generics = if types.is_empty() {
        quote!()
    } else {
        quote!(<#(#types: dreamvm_nif::Encode),*>)
    };
    let construct = quote!(#owner { #(#fields: Some(#patterns)),* });
    quote! {
        // Retain the exact Rust spelling to avoid generated-name collisions.
        #[allow(non_camel_case_types)]
        struct #owner #generics { #(#fields: Option<#types>),* }

        impl #encode_generics dreamvm_nif::Encode for #owner #generics {
            fn owned_role_count(&self) -> usize {
                0usize #(.saturating_add(dreamvm_nif::Encode::owned_role_count(
                    self.#fields.as_ref().expect("one original import argument")
                )))*
            }
            fn encode<'__build>(
                &self,
                context: &mut dreamvm_nif::EncodeContext<'__build, '_>,
            ) -> Result<dreamvm_nif::__private::BuiltTerm<'__build>, dreamvm_nif::__private::RegionSetTermBuildRejection> {
                let values: [dreamvm_nif::__private::BuiltTerm<'__build>; #count] = [#(dreamvm_nif::Encode::encode(
                    self.#fields.as_ref().expect("one original import argument"), context
                )?),*];
                let mut tail = context.nil()?;
                for value in values.into_iter().rev() { tail = context.cons(value, tail)?; }
                Ok(tail)
            }
        }
        impl #encode_generics dreamvm_nif::imports::ProcessImportArguments for #owner #generics {
            fn retire(mut self) -> ::std::thread::Result<()> {
                let retirements: [::std::thread::Result<()>; #count] = [#(
                    ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| drop(self.#fields.take())))
                ),*];
                let mut incident = None;
                for retirement in retirements {
                    if let Err(later) = retirement {
                        if incident.is_none() { incident = Some(later); }
                        else { dreamvm_nif::imports::retire_process_import_value(later); }
                    }
                }
                match incident { Some(incident) => Err(incident), None => Ok(()) }
            }
        }
        impl #generics Drop for #owner #generics {
            fn drop(&mut self) {
                #(dreamvm_nif::imports::retire_process_import_value(self.#fields.take());)*
            }
        }

        #[doc = "Prepare this typed call during a serialized callback. The returned owner retains no callback borrow and can enter its existing Apply action."]
        #visibility fn #prepare_name<__H: dreamvm_nif::imports::PrepareProcessImportHost>(
            host: &mut __H, #(#declarations),*
        ) -> Result<dreamvm_nif::imports::ProcessImport<#result>, dreamvm_nif::ImportError> {
            let arguments = dreamvm_nif::imports::PrepareProcessImportHost::prepare_process_import(host, &#registration, #construct)?;
            Ok(dreamvm_nif::imports::ProcessImport::new(&#registration, arguments))
        }

        #(#docs)*
        #[doc = "Run under the exclusive process context. Arguments encode and retire before the returned future is polled. Dropping an active call cancels its original process."]
        #visibility fn #name<'__process, __H: dreamvm_nif::imports::AsyncProcessImportHost>(
            host: &'__process mut __H, #(#declarations),*
        ) -> impl ::core::future::Future<Output = Result<#result, dreamvm_nif::ImportError>> + Send + '__process + use<'__process, __H> {
            let prepared = dreamvm_nif::imports::PrepareProcessImportHost::prepare_process_import(host, &#registration, #construct)
                .map(dreamvm_nif::imports::PreparedProcessImport::new);
            async move {
                let value = dreamvm_nif::imports::AsyncProcessImportHost::invoke_process_import(host, &#registration, prepared?.into_recipe()).await?;
                dreamvm_nif::imports::decode_process_import(value)
            }
        }

        #[doc = "Run under the exclusive thread context, retaining its original OS thread. There is no isolated helper or per-import timeout."]
        #visibility fn #blocking_name<__H: dreamvm_nif::imports::BlockingProcessImportHost>(
            host: &mut __H, #(#declarations),*
        ) -> Result<#result, dreamvm_nif::ImportError> {
            let arguments = dreamvm_nif::imports::PrepareProcessImportHost::prepare_process_import(host, &#registration, #construct)?;
            let value = dreamvm_nif::imports::BlockingProcessImportHost::invoke_process_import(host, &#registration, arguments)?;
            dreamvm_nif::imports::decode_process_import(value)
        }

        #[doc = "Run under the exclusive cooperative Fiber context. Arguments retire before suspension; execution uses the original process and scheduler thread."]
        #visibility fn #fiber_name<__H: dreamvm_nif::imports::FiberProcessImportHost>(
            host: &mut __H, #(#declarations),*
        ) -> Result<#result, dreamvm_nif::ImportError> {
            let arguments = dreamvm_nif::imports::PrepareProcessImportHost::prepare_process_import(host, &#registration, #construct)?;
            let value = dreamvm_nif::imports::FiberProcessImportHost::invoke_process_import(host, &#registration, arguments)?;
            dreamvm_nif::imports::decode_process_import(value)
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
    let declared_names: std::collections::HashSet<String> = module
        .fns
        .iter()
        .map(|function| rust_identifier(&function.sig.ident))
        .collect();
    let mut declared_targets = std::collections::HashSet::new();
    for function in &module.fns {
        let wire_name = inferred_wire_name(&function.sig.ident);
        check_atom_length(&wire_name, &function.sig.ident)?;
        let arity = function.sig.inputs.len();
        if !declared_targets.insert((wire_name.clone(), arity)) {
            return Err(syn::Error::new_spanned(
                &function.sig.ident,
                format!(
                    "more than one import resolves to the BEAM function `{wire_name}/{arity}`; rename one Rust declaration so each import has a distinct target"
                ),
            ));
        }
    }

    let mut items = Vec::new();
    for f in &module.fns {
        let mut import_attrs = f
            .attrs
            .iter()
            .filter(|attribute| attribute.path().is_ident("import"));
        let import_attr = import_attrs.next().ok_or_else(|| {
            syn::Error::new_spanned(
                &f.sig.ident,
                "every function inside `#[beam_module]` must carry `#[import]` \
                     or `#[import(process)]`",
            )
        })?;
        if let Some(duplicate) = import_attrs.next() {
            return Err(syn::Error::new_spanned(
                duplicate,
                "duplicate `#[import]` attribute on one function",
            ));
        }
        let process = parse_import_attr(import_attr)?;
        check_import_signature(f)?;

        let fn_name = &f.sig.ident;
        let rust_fn_name = fn_name.unraw();
        let blocking_fn_name = format_ident!("{}_blocking", rust_fn_name);
        let fiber_fn_name = format_ident!("{}_fiber", rust_fn_name);
        let prepare_fn_name = format_ident!("{}_prepare", rust_fn_name);
        {
            for generated_name in [&blocking_fn_name]
                .into_iter()
                .chain(::core::iter::once(&fiber_fn_name))
                .chain(process.then_some(&prepare_fn_name))
            {
                if declared_names.contains(&generated_name.to_string()) {
                    return Err(syn::Error::new_spanned(
                        fn_name,
                        format!(
                            "cannot generate `{generated_name}` for `{fn_name}` because the module \
                             already declares that name"
                        ),
                    ));
                }
            }
        }
        let fn_vis = &f.vis;
        let fn_docs: Vec<_> = f
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("doc"))
            .collect();
        let fn_str = inferred_wire_name(fn_name);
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
        let arity = args.len() as u32;

        let arg_decls: Vec<_> = args
            .iter()
            .map(|pt| {
                let pat = &pt.pat;
                let ty = &pt.ty;
                quote!( #pat: #ty )
            })
            .collect();
        let selected_arg_sources: Vec<_> = args
            .iter()
            .map(|pt| {
                let pat = &pt.pat;
                quote! { dreamvm_nif::EncodeSource::from_owned(#pat) }
            })
            .collect();
        let selected_arg_recipes: Vec<_> = args
            .iter()
            .map(|pt| {
                let pat = &pt.pat;
                quote! {
                    dreamvm_nif::EncodeRecipe::try_from_owned(#pat)
                        .map_err(|failure| {
                            drop(failure);
                            dreamvm_nif::ImportError::EncodingUnavailable
                        })?
                }
            })
            .collect();

        let ok_ty = import_return_type(&f.sig.output)?;
        if let ReturnType::Type(_, ty) = &f.sig.output {
            reject_ambiguous_byte_list(ty, "typed import return", "decodes")?;
        }
        let reg_name = format_ident!("{}_{}_IMPORT", rust_fn_str.to_uppercase(), arity);
        let reg_init = quote! {
            dreamvm_nif::imports::BeamImportRegistration {
                module: #module_str,
                function: #fn_str,
                arity: #arity,
            }
        };

        let wrapper = if process {
            process_import_wrapper(
                f,
                &reg_name,
                &ok_ty,
                &blocking_fn_name,
                &fiber_fn_name,
                &prepare_fn_name,
            )
        } else {
            let blocking_arg_decls = arg_decls.clone();
            let fiber_arg_decls = arg_decls.clone();
            quote! {

                #(#fn_docs)*
                #[doc = ""]
                #[doc = "The timeout bounds VM execution and the reply wait. Dropping the future cancels the isolated helper process."]
                #fn_vis async fn #fn_name<__H: dreamvm_nif::imports::AsyncImportHost>(
                    host: &__H,
                    #(#arg_decls,)*
                    __timeout: ::core::time::Duration,
                ) -> ::core::result::Result<#ok_ty, dreamvm_nif::ImportError> {
                    let __args: ::std::vec::Vec<dreamvm_nif::EncodeSource> =
                        ::std::vec![ #(#selected_arg_sources),* ];
                    dreamvm_nif::imports::invoke_and_decode_async(
                        host,
                        &#reg_name,
                        __args,
                        __timeout,
                    ).await
                }

                #[doc = concat!("Call [`", stringify!(#fn_name),
                    "`] from a blocking OS thread.")]
                #[doc = ""]
                #[doc = "The timeout bounds VM execution and the reply wait. Ordinary OS threads and `tokio::task::spawn_blocking` are supported. A direct call from a multi-thread Tokio task hands off its worker; a current-thread runtime or DREAM scheduler/fiber panics. Prefer the async or fiber wrapper in those contexts."]
                #fn_vis fn #blocking_fn_name<__H: dreamvm_nif::imports::BlockingImportHost>(
                    host: &__H,
                    #(#blocking_arg_decls,)*
                    __timeout: ::core::time::Duration,
                ) -> ::core::result::Result<#ok_ty, dreamvm_nif::ImportError> {
                    let __args: ::std::vec::Vec<dreamvm_nif::EncodeSource> =
                        ::std::vec![ #(#selected_arg_sources),* ];
                    dreamvm_nif::imports::invoke_and_decode(
                        host,
                        &#reg_name,
                        __args,
                        __timeout,
                    )
                }

                #[doc = concat!("Call [`", stringify!(#fn_name),
                    "`] from a scheduler fiber on an isolated BEAM process.")]
                #[doc = ""]
                #[doc = "The fiber parks until the call returns or its timeout expires. Exiting the fiber cancels the helper process."]
                #fn_vis fn #fiber_fn_name<__H: dreamvm_nif::imports::FiberImportHost>(
                    host: &mut __H,
                    #(#fiber_arg_decls,)*
                    __timeout: ::core::time::Duration,
                ) -> ::core::result::Result<#ok_ty, dreamvm_nif::ImportError> {
                    let __args: ::std::vec::Vec<dreamvm_nif::EncodeRecipe> =
                        ::std::vec![ #(#selected_arg_recipes),* ];
                    dreamvm_nif::imports::invoke_and_decode_fiber(
                        host,
                        &#reg_name,
                        __args,
                        __timeout,
                    )
                }

            }
        };

        {
            items.push(quote! {
                #[allow(non_upper_case_globals)]
                static #reg_name: dreamvm_nif::imports::BeamImportRegistration = #reg_init;

                dreamvm_nif::inventory::submit! { #reg_init }

                #wrapper
            });
        }
    }

    Ok(quote! {
        #(#mod_attrs)*
        #mod_vis mod #mod_name {
            // Import the caller-scope types (Policy, RulesError, ..) the import
            // signatures name.
            #[allow(unused_imports)]
            use super::*;
            #[allow(unused_imports)]
            use #nif_path as dreamvm_nif;

            #(#items)*
        }
    })
}

#[cfg(test)]
mod tests {
    use super::inferred_wire_name;
    use proc_macro2::Span;
    use syn::Ident;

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
