//! Derive macros and attributes for the typed Rust and BEAM boundary.
//!
//! Generate `Encode`, `Decode`, and `DecodeRef` implementations for Rust
//! structs and enums, plus typed request bindings, NIF resource types, BEAM
//! module imports, and `application:get_env` accessors. Each macro resolves its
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
//! - `#[term(untagged)]` on an enum yields a decode-only union of newtype
//!   variants, tried in declaration order. Their wire shapes must be distinct.
//!
//! Field and variant names follow canonical snake case: acronym runs stay
//! together (`TCPReady` becomes `tcp_ready`) and raw-identifier prefixes are
//! stripped (`r#type` becomes `type`). `#[term(rename = "...")]` emits an
//! explicit name verbatim. `#[term(default)]` lets a map field fall back to
//! `Default` when its key is absent. `#[term(byte_list)]` confirms that a
//! `Vec<u8>` field carries an integer list rather than a binary; a direct
//! `Vec<u8>` boundary type is rejected so the shape is never ambiguous.
//! `#[beam_module]` and `#[app_env]` use `ByteList` for that integer-list
//! shape and `Bytes` for a binary, with the same rejection rule.
//!
//! Generated decoders compare atom names by value without interning input, and
//! reject duplicate map keys and duplicate variant tags when the Rust type
//! compiles.
//!
//! # Main entry points
//!
//! - [`Encode`] / [`Decode`] / [`DecodeRef`]: derive the term codec for a
//!   struct or enum.
//! - [`Inspect`]: render typed service state for `sys:get_state/1`.
//! - [`Request`]: mark a type as a typed synchronous request paired with
//!   `#[reply(Type)]`.
//! - [`resource`]: register a NIF resource type for `dreamvm:resource_info`.
//! - [`beam_module`]: generate typed Rust calls into a BEAM module's functions.
//! - [`app_env`]: generate typed `application:get_env` accessors.
//!
//! # Related crates
//!
//! - `dreamvm-nif` defines the `Encode`, `Decode`, `DecodeRef`, and `Inspect`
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

use heck::ToSnakeCase;
use proc_macro::TokenStream;
use proc_macro_crate::{FoundCrate, crate_name};
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::ext::IdentExt;
use syn::visit::Visit;
use syn::{
    Data, DeriveInput, Fields, ForeignItemFn, GenericParam, Ident, Lifetime, LifetimeParam, LitStr,
    ReturnType, Token, Type, Visibility, parse_macro_input, spanned::Spanned,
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
    untagged: bool,
    default: bool,
    byte_list: bool,
}

impl TermAttrs {
    fn is_empty(&self) -> bool {
        self.rename.is_none()
            && self.tag.is_none()
            && !self.tuple
            && !self.untagged
            && !self.default
            && !self.byte_list
    }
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
            } else if meta.path.is_ident("untagged") {
                if out.untagged {
                    return Err(meta.error("duplicate `untagged` option"));
                }
                out.untagged = true;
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
                out.rename = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("tag") {
                if out.tag.is_some() {
                    return Err(meta.error("duplicate `tag` option"));
                }
                out.tag = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else {
                return Err(meta.error(
                    "unknown `#[term(...)]` option; expected one of: `tuple`, \
                     `tag = \"...\"`, `untagged`, `rename = \"...\"`, `default`, \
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
        let name = attrs.rename.unwrap_or_else(|| inferred_wire_name(ident));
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
        let tag = attrs
            .rename
            .unwrap_or_else(|| inferred_wire_name(&variant.ident));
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
            if container.rename.is_some()
                || container.default
                || container.untagged
                || container.byte_list
            {
                return Err(syn::Error::new_spanned(
                    input,
                    "a struct supports `#[term(tuple)]` or `#[term(tag = \"...\")]`; `rename`, `default`, and `byte_list` belong on fields, and `untagged` belongs on an enum",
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
                    "an enum container supports only `#[term(untagged)]`; put `rename` or `tuple` on individual variants",
                ));
            }
            for variant in &data.variants {
                let attrs = parse_term_attrs(&variant.attrs)?;
                if container.untagged && !attrs.is_empty() {
                    return Err(syn::Error::new_spanned(
                        variant,
                        "variants inside an untagged enum do not have tags or field-layout options",
                    ));
                }
                if attrs.tag.is_some() || attrs.default || attrs.untagged || attrs.byte_list {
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
            if attrs.rename.is_some()
                || attrs.tag.is_some()
                || attrs.tuple
                || attrs.untagged
                || attrs.default
            {
                return Err(syn::Error::new_spanned(
                    field,
                    "`rename` and `default` apply only to map fields; tuple fields are positional",
                ));
            }
        } else if attrs.tuple || attrs.tag.is_some() || attrs.untagged {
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

    if container.untagged {
        return Err(syn::Error::new_spanned(
            ident,
            "`#[term(untagged)]` supports decoding only because its output shape \
             would be ambiguous. Remove `Encode` from the derive list, or use a \
             tagged enum when values also need to be encoded.",
        ));
    }

    let mut generics = input.generics.clone();
    bound_codec_fields(
        &mut generics,
        &input.data,
        ident,
        &quote!(dreamvm_nif::Encode),
        false,
    )?;
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    let body = match &input.data {
        Data::Struct(s) => encode_struct_body(&container, ident, &s.fields)?,
        Data::Enum(e) => {
            let arms = encode_enum_body(e, false)?;
            quote! { __b.produce(match self { #arms }) }
        }
        Data::Union(_) => {
            return Err(syn::Error::new(
                input.span(),
                "Encode cannot be derived for unions",
            ));
        }
    };
    let owned_body = match &input.data {
        Data::Struct(s) => encode_struct_owned_body(&container, ident, &s.fields)?,
        Data::Enum(e) => {
            let arms = encode_enum_body(e, true)?;
            quote! { __b.produce(match self { #arms }) }
        }
        Data::Union(_) => unreachable!("unions were rejected above"),
    };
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

            dreamvm_nif::__private::__dreamvm_nif_codec_boundary! {
                default {
                    impl #impl_generics dreamvm_nif::Encode for #ident #ty_generics #where_clause {
                        fn encode(&self, __b: &mut dreamvm_nif::TermBuilder) {
                            #body
                        }

                        fn encode_owned(self, __b: &mut dreamvm_nif::TermBuilder) {
                            #owned_body
                        }
                    }
                }
                selected {
                    impl #impl_generics dreamvm_nif::Encode for #ident #ty_generics #where_clause {
                        fn selected_owned_role_count(&self) -> usize {
                            #selected_count
                        }

                        fn encode_selected<'__dreamvm_build>(
                            &self,
                            __context: &mut dreamvm_nif::SelectedEncodeContext<'__dreamvm_build, '_>,
                        ) -> ::core::result::Result<
                            dreamvm_nif::__private::BuiltTerm<'__dreamvm_build>,
                            dreamvm_nif::__private::RegionSetTermBuildRejection,
                        > {
                            #selected_body
                        }
                    }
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
                quote!(dreamvm_nif::Encode::selected_owned_role_count(#access))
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
                                    dreamvm_nif::Encode::selected_owned_role_count(#bindings)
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
                                    dreamvm_nif::Encode::selected_owned_role_count(#bindings)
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
        let tag = container
            .tag
            .clone()
            .unwrap_or_else(|| inferred_wire_name(ident));
        let values = fields.iter().enumerate().map(|(index, field)| {
            let access = match &field.ident {
                Some(ident) => quote!(&self.#ident),
                None => {
                    let index = syn::Index::from(index);
                    quote!(&self.#index)
                }
            };
            quote!(dreamvm_nif::Encode::encode_selected(#access, __context)?)
        });
        Ok(quote! {
            let __tag = __context.atom(dreamvm_nif::__private::known_atom(#tag))?;
            let __fields = [__tag, #(#values),*];
            __context.tuple(&__fields)
        })
    } else {
        let Fields::Named(named) = fields else {
            unreachable!("non-tuple-shaped structs always have named fields")
        };
        validate_unique_map_fields(&named.named)?;
        let mut pushes = Vec::new();
        for field in &named.named {
            let id = field.ident.as_ref().expect("named field");
            let attrs = parse_term_attrs(&field.attrs)?;
            let key = attrs.rename.unwrap_or_else(|| inferred_wire_name(id));
            if option_inner(&field.ty).is_some() {
                pushes.push(quote! {
                    if let ::core::option::Option::Some(__value) = &self.#id {
                        __pairs.push((
                            dreamvm_nif::__private::known_atom(#key),
                            dreamvm_nif::Encode::encode_selected(__value, __context)?,
                        ));
                    }
                });
            } else {
                pushes.push(quote! {
                    __pairs.push((
                        dreamvm_nif::__private::known_atom(#key),
                        dreamvm_nif::Encode::encode_selected(&self.#id, __context)?,
                    ));
                });
            }
        }
        Ok(quote! {
            let mut __pairs = ::std::vec::Vec::new();
            #(#pushes)*
            __pairs.sort_by(|left, right| left.0.cmp(&right.0));
            __context.ordered_atom_map(&__pairs)
        })
    }
}

fn selected_encode_enum_body(data: &syn::DataEnum) -> syn::Result<TokenStream2> {
    let mut arms = Vec::new();
    for variant in &data.variants {
        let ident = &variant.ident;
        let attrs = parse_term_attrs(&variant.attrs)?;
        let tag = attrs
            .rename
            .clone()
            .unwrap_or_else(|| inferred_wire_name(ident));
        match &variant.fields {
            Fields::Unit => arms.push(quote! {
                Self::#ident => __context.atom(dreamvm_nif::__private::known_atom(#tag)),
            }),
            Fields::Unnamed(fields) => {
                let bindings = (0..fields.unnamed.len())
                    .map(|index| format_ident!("__field_{index}"))
                    .collect::<Vec<_>>();
                let values = bindings.iter().map(
                    |binding| quote!(dreamvm_nif::Encode::encode_selected(#binding, __context)?),
                );
                arms.push(quote! {
                    Self::#ident(#(#bindings),*) => {
                        let __tag = __context.atom(dreamvm_nif::__private::known_atom(#tag))?;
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
                let values = bindings.iter().map(
                    |binding| quote!(dreamvm_nif::Encode::encode_selected(#binding, __context)?),
                );
                arms.push(quote! {
                    Self::#ident { #(#bindings),* } => {
                        let __tag = __context.atom(dreamvm_nif::__private::known_atom(#tag))?;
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
                let mut pushes = Vec::new();
                for field in &fields.named {
                    let field_id = field.ident.as_ref().expect("named field");
                    let field_attrs = parse_term_attrs(&field.attrs)?;
                    let key = field_attrs
                        .rename
                        .unwrap_or_else(|| inferred_wire_name(field_id));
                    pushes.push(quote! {
                        __pairs.push((
                            dreamvm_nif::__private::known_atom(#key),
                            dreamvm_nif::Encode::encode_selected(#field_id, __context)?,
                        ));
                    });
                }
                arms.push(quote! {
                    Self::#ident { #(#bindings),* } => {
                        let mut __pairs = ::std::vec::Vec::new();
                        #(#pushes)*
                        __pairs.sort_by(|left, right| left.0.cmp(&right.0));
                        let __payload = __context.ordered_atom_map(&__pairs)?;
                        let __tag = __context.atom(dreamvm_nif::__private::known_atom(#tag))?;
                        __context.tuple(&[__tag, __payload])
                    }
                });
            }
        }
    }
    Ok(quote!(match self { #(#arms)* }))
}

fn encode_struct_body(
    container: &TermAttrs,
    ident: &Ident,
    fields: &Fields,
) -> syn::Result<TokenStream2> {
    if is_tuple_shaped(container, fields) {
        // Tagged tuple: {tag, f0, f1, ...}. tag defaults to snake(TypeName).
        let tag = container
            .tag
            .clone()
            .unwrap_or_else(|| inferred_wire_name(ident));
        let mut elems = vec![quote! { dreamvm_nif::__private::atom(#tag) }];
        for (i, f) in fields.iter().enumerate() {
            let access = match &f.ident {
                Some(id) => quote!(&self.#id),
                None => {
                    let idx = syn::Index::from(i);
                    quote!(&self.#idx)
                }
            };
            elems.push(quote! { dreamvm_nif::__private::encode(#access) });
        }
        Ok(quote! { __b.produce(dreamvm_nif::__private::tuple(::std::vec![ #(#elems),* ])) })
    } else {
        // struct -> map (default), with Option-field key omission.
        let Fields::Named(named) = fields else {
            unreachable!("non-tuple-shaped structs always have named fields")
        };
        validate_unique_map_fields(&named.named)?;
        let mut pushes = Vec::new();
        for f in fields {
            let id = f.ident.as_ref().unwrap();
            let attrs = parse_term_attrs(&f.attrs)?;
            let key = attrs.rename.unwrap_or_else(|| inferred_wire_name(id));
            if option_inner(&f.ty).is_some() {
                // None omits the key (the symmetric partner of absent -> None).
                pushes.push(quote! {
                    if let ::core::option::Option::Some(__v) = &self.#id {
                        __pairs.push((
                            dreamvm_nif::__private::atom(#key),
                            dreamvm_nif::__private::encode(__v),
                        ));
                    }
                });
            } else {
                pushes.push(quote! {
                    __pairs.push((
                        dreamvm_nif::__private::atom(#key),
                        dreamvm_nif::__private::encode(&self.#id),
                    ));
                });
            }
        }
        Ok(quote! {
            let mut __pairs: ::std::vec::Vec<(
                dreamvm_nif::__private::Term,
                dreamvm_nif::__private::Term,
            )> = ::std::vec::Vec::new();
            #(#pushes)*
            __b.produce(dreamvm_nif::__private::map(__pairs))
        })
    }
}

fn encode_struct_owned_body(
    container: &TermAttrs,
    ident: &Ident,
    fields: &Fields,
) -> syn::Result<TokenStream2> {
    let (destructure, bindings): (TokenStream2, Vec<Ident>) = match fields {
        Fields::Named(named) => {
            let ids = named
                .named
                .iter()
                .map(|field| field.ident.clone().expect("named field"))
                .collect::<Vec<_>>();
            (quote! { let Self { #(#ids),* } = self; }, ids)
        }
        Fields::Unnamed(unnamed) => {
            let ids = (0..unnamed.unnamed.len())
                .map(|index| format_ident!("__f{index}"))
                .collect::<Vec<_>>();
            (quote! { let Self( #(#ids),* ) = self; }, ids)
        }
        Fields::Unit => (quote! {}, Vec::new()),
    };

    if is_tuple_shaped(container, fields) {
        let tag = container
            .tag
            .clone()
            .unwrap_or_else(|| inferred_wire_name(ident));
        let elems = bindings
            .iter()
            .map(|binding| quote! { dreamvm_nif::__private::encode_owned(#binding) });
        Ok(quote! {
            #destructure
            __b.produce(dreamvm_nif::__private::tuple(::std::vec![
                dreamvm_nif::__private::atom(#tag),
                #(#elems),*
            ]))
        })
    } else {
        let Fields::Named(named) = fields else {
            unreachable!("non-tuple-shaped structs always have named fields")
        };
        validate_unique_map_fields(&named.named)?;
        let mut pushes = Vec::new();
        for field in &named.named {
            let id = field.ident.as_ref().expect("named field");
            let attrs = parse_term_attrs(&field.attrs)?;
            let key = attrs.rename.unwrap_or_else(|| inferred_wire_name(id));
            if option_inner(&field.ty).is_some() {
                pushes.push(quote! {
                    if let ::core::option::Option::Some(__v) = #id {
                        __pairs.push((
                            dreamvm_nif::__private::atom(#key),
                            dreamvm_nif::__private::encode_owned(__v),
                        ));
                    }
                });
            } else {
                pushes.push(quote! {
                    __pairs.push((
                        dreamvm_nif::__private::atom(#key),
                        dreamvm_nif::__private::encode_owned(#id),
                    ));
                });
            }
        }
        Ok(quote! {
            #destructure
            let mut __pairs: ::std::vec::Vec<(
                dreamvm_nif::__private::Term,
                dreamvm_nif::__private::Term,
            )> = ::std::vec::Vec::new();
            #(#pushes)*
            __b.produce(dreamvm_nif::__private::map(__pairs))
        })
    }
}

// ===========================================================================
// #[derive(Inspect)]
// ===========================================================================

/// Derive `Inspect` for typed service state exposed through `sys:get_state/1`.
///
/// Each named field renders under its canonical wire name through its `Encode`
/// implementation. `#[term(rename = "...")]` supplies an explicit key, and
/// `#[inspect(redact)]` renders the value as `'$redacted'`. Only structs with
/// named fields are supported.
#[proc_macro_derive(Inspect, attributes(inspect, term))]
pub fn derive_inspect(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_inspect(input, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[allow(non_snake_case)]
#[proc_macro_derive(NativeInspect, attributes(inspect, term))]
pub fn derive_native_inspect(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_inspect(input, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_inspect(input: DeriveInput, target: ExpansionTarget) -> syn::Result<TokenStream2> {
    let ident = &input.ident;
    let nif_path = sdk_component_path(SdkComponent::Nif, target);

    let fields = match &input.data {
        Data::Struct(s) => &s.fields,
        _ => {
            return Err(syn::Error::new(
                input.span(),
                "Inspect can only be derived for structs (process state is a \
                 struct; a map render needs named fields)",
            ));
        }
    };

    // The map render needs field names.
    let named = match fields {
        Fields::Named(n) => &n.named,
        _ => {
            return Err(syn::Error::new_spanned(
                ident,
                "Inspect requires a struct with NAMED fields (the map keys are \
                 the field names)",
            ));
        }
    };
    validate_unique_map_fields(named)?;

    // Only visible fields render via `Encode`. A redacted secret is never
    // converted and therefore does not need to implement the codec.
    let mut generics = input.generics.clone();
    let type_params = generics
        .type_params()
        .map(|parameter| parameter.ident.clone())
        .collect::<Vec<_>>();
    let visible_types = named
        .iter()
        .filter_map(|field| {
            let ty = &field.ty;
            match field_inspect_redacts(&field.attrs) {
                Ok(false) => Some(Ok(codec_bound_types(ty, ident, &type_params))),
                Ok(true) => None,
                Err(error) => Some(Err(error)),
            }
        })
        .collect::<syn::Result<Vec<_>>>()?
        .into_iter()
        .flatten()
        .collect::<Vec<_>>();
    if !visible_types.is_empty() {
        let where_clause = generics.make_where_clause();
        for ty in visible_types {
            where_clause
                .predicates
                .push(syn::parse_quote!(#ty: dreamvm_nif::Encode));
        }
    }
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    let mut pushes = Vec::new();
    for f in named {
        let id = f.ident.as_ref().expect("named field has an ident");
        let attrs = parse_term_attrs(&f.attrs)?;
        let key = attrs.rename.unwrap_or_else(|| inferred_wire_name(id));
        if field_inspect_redacts(&f.attrs)? {
            pushes.push(quote! {
                __pairs.push((
                    dreamvm_nif::__private::atom(#key),
                    dreamvm_nif::__private::redacted(),
                ));
            });
        } else {
            pushes.push(quote! {
                __pairs.push((
                    dreamvm_nif::__private::atom(#key),
                    dreamvm_nif::__private::encode(&self.#id),
                ));
            });
        }
    }

    Ok(quote! {
        const _: () = {
            #[allow(unused_imports)]
            use #nif_path as dreamvm_nif;

            impl #impl_generics dreamvm_nif::Inspect for #ident #ty_generics #where_clause {
                fn inspect(&self) -> dreamvm_nif::__private::Term {
                    let mut __pairs: ::std::vec::Vec<(
                        dreamvm_nif::__private::Term,
                        dreamvm_nif::__private::Term,
                    )> = ::std::vec::Vec::new();
                    #(#pushes)*
                    dreamvm_nif::__private::map(__pairs)
                }
            }
        };
    })
}

/// Whether a field carries `#[inspect(redact)]`.
fn field_inspect_redacts(attrs: &[syn::Attribute]) -> syn::Result<bool> {
    let mut redact = false;
    for attr in attrs {
        if !attr.path().is_ident("inspect") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("redact") {
                redact = true;
                Ok(())
            } else {
                Err(meta.error("unknown `#[inspect(...)]` option; expected `redact`"))
            }
        })?;
    }
    Ok(redact)
}

fn encode_enum_body(e: &syn::DataEnum, owned: bool) -> syn::Result<TokenStream2> {
    validate_unique_variant_tags(&e.variants)?;
    let encode = if owned {
        format_ident!("encode_owned")
    } else {
        format_ident!("encode")
    };
    let mut arms = Vec::new();
    for v in &e.variants {
        let vid = &v.ident;
        let vattrs = parse_term_attrs(&v.attrs)?;
        let tag = vattrs
            .rename
            .clone()
            .unwrap_or_else(|| inferred_wire_name(vid));

        let arm = match &v.fields {
            Fields::Unit => quote! {
                Self::#vid => dreamvm_nif::__private::atom(#tag),
            },
            Fields::Unnamed(unnamed) => {
                let binds: Vec<_> = (0..unnamed.unnamed.len())
                    .map(|i| format_ident!("__f{i}"))
                    .collect();
                quote! {
                    Self::#vid( #(#binds),* ) => dreamvm_nif::__private::tuple(::std::vec![
                        dreamvm_nif::__private::atom(#tag),
                        #( dreamvm_nif::__private::#encode(#binds) ),*
                    ]),
                }
            }
            Fields::Named(named) => {
                let ids: Vec<_> = named
                    .named
                    .iter()
                    .map(|f| f.ident.clone().unwrap())
                    .collect();
                if vattrs.tuple {
                    quote! {
                        Self::#vid { #(#ids),* } => dreamvm_nif::__private::tuple(::std::vec![
                            dreamvm_nif::__private::atom(#tag),
                            #( dreamvm_nif::__private::#encode(#ids) ),*
                        ]),
                    }
                } else {
                    validate_unique_map_fields(&named.named)?;
                    let mut pushes = Vec::new();
                    for f in &named.named {
                        let id = f.ident.as_ref().unwrap();
                        let fattrs = parse_term_attrs(&f.attrs)?;
                        let key = fattrs.rename.unwrap_or_else(|| inferred_wire_name(id));
                        if option_inner(&f.ty).is_some() {
                            pushes.push(quote! {
                                if let ::core::option::Option::Some(__v) = #id {
                                    __pairs.push((
                                        dreamvm_nif::__private::atom(#key),
                                        dreamvm_nif::__private::#encode(__v),
                                    ));
                                }
                            });
                        } else {
                            pushes.push(quote! {
                                __pairs.push((
                                    dreamvm_nif::__private::atom(#key),
                                    dreamvm_nif::__private::#encode(#id),
                                ));
                            });
                        }
                    }
                    quote! {
                        Self::#vid { #(#ids),* } => {
                            let mut __pairs = ::std::vec::Vec::new();
                            #(#pushes)*
                            dreamvm_nif::__private::tuple(::std::vec![
                                dreamvm_nif::__private::atom(#tag),
                                dreamvm_nif::__private::map(__pairs),
                            ])
                        },
                    }
                }
            }
        };
        arms.push(arm);
    }
    Ok(quote! { #(#arms)* })
}

// ===========================================================================
// #[derive(Decode)] / #[derive(DecodeRef)]
// ===========================================================================

/// Which decode trait the expansion targets. `Owned` produces
/// `impl Decode` (tier-portable); `Ref` produces `impl<'a> DecodeRef<'a>`
/// (zero-copy, borrows the term backing).
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Owned,
    Ref,
}

impl Mode {
    /// `__private` helper for a REQUIRED map field.
    fn req_helper(self) -> Ident {
        match self {
            Mode::Owned => format_ident!("map_field"),
            Mode::Ref => format_ident!("map_field_ref"),
        }
    }
    /// `__private` helper for a `#[term(default)]` map field.
    fn default_helper(self) -> Ident {
        match self {
            Mode::Owned => format_ident!("map_field_or_default"),
            Mode::Ref => format_ident!("map_field_or_default_ref"),
        }
    }
    /// `__private` helper for an `Option<T>` (absent-tolerant) map field.
    fn opt_helper(self) -> Ident {
        match self {
            Mode::Owned => format_ident!("map_field_optional"),
            Mode::Ref => format_ident!("map_field_optional_ref"),
        }
    }
    /// `__private` helper decoding one tuple element.
    fn elem_helper(self) -> Ident {
        match self {
            Mode::Owned => format_ident!("elem"),
            Mode::Ref => format_ident!("elem_ref"),
        }
    }
    /// The trait method a field's own decode goes through (untagged / enum
    /// newtype payloads call the field type's decode directly).
    fn field_decode(self, ty: &Type, src: TokenStream2) -> TokenStream2 {
        match self {
            Mode::Owned => quote!( <#ty as dreamvm_nif::Decode>::decode(#src) ),
            Mode::Ref => quote!( <#ty as dreamvm_nif::DecodeRef>::decode_ref(#src) ),
        }
    }
}

/// Derive `dreamvm_nif::Decode` for an owned Rust value.
#[proc_macro_derive(Decode, attributes(term))]
pub fn derive_decode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_decode(input, Mode::Owned, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[allow(non_snake_case)]
#[proc_macro_derive(NativeDecode, attributes(term))]
pub fn derive_native_decode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_decode(input, Mode::Owned, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive `dreamvm_nif::DecodeRef` for a value that borrows its term backing.
///
/// Every field must also implement `DecodeRef`; owned-only fields such as
/// `String` produce a trait-bound diagnostic.
#[proc_macro_derive(DecodeRef, attributes(term))]
pub fn derive_decode_ref(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_decode(input, Mode::Ref, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[allow(non_snake_case)]
#[proc_macro_derive(NativeDecodeRef, attributes(term))]
pub fn derive_native_decode_ref(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_decode(input, Mode::Ref, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_decode(
    input: DeriveInput,
    mode: Mode,
    target: ExpansionTarget,
) -> syn::Result<TokenStream2> {
    validate_term_attribute_locations(&input)?;
    let ident = &input.ident;
    let container = parse_term_attrs(&input.attrs)?;
    let nif_path = sdk_component_path(SdkComponent::Nif, target);

    let used_lifetimes = input
        .generics
        .lifetimes()
        .map(|param| param.lifetime.ident.to_string())
        .collect::<std::collections::HashSet<_>>();
    let mut decode_lifetime_name = "__dreamvm_term".to_owned();
    let mut suffix = 0_u32;
    while used_lifetimes.contains(&decode_lifetime_name) {
        suffix += 1;
        decode_lifetime_name = format!("__dreamvm_term_{suffix}");
    }
    let life = Lifetime::new(&format!("'{decode_lifetime_name}"), Span::call_site());

    let mut impl_generics_src = input.generics.clone();
    if mode == Mode::Ref {
        impl_generics_src
            .params
            .insert(0, GenericParam::Lifetime(LifetimeParam::new(life.clone())));
        let output_lifetimes = input
            .generics
            .lifetimes()
            .map(|param| param.lifetime.clone())
            .collect::<Vec<_>>();
        let where_clause = impl_generics_src.make_where_clause();
        for output_lifetime in output_lifetimes {
            where_clause
                .predicates
                .push(syn::parse_quote!(#life: #output_lifetime));
        }
    }
    let trait_path = match mode {
        Mode::Owned => quote!(dreamvm_nif::Decode),
        Mode::Ref => quote!(dreamvm_nif::DecodeRef<#life>),
    };
    bound_codec_fields(
        &mut impl_generics_src,
        &input.data,
        ident,
        &trait_path,
        true,
    )?;

    let (impl_generics, _, where_clause) = impl_generics_src.split_for_impl();
    let (_, ty_generics, _) = input.generics.split_for_impl();
    let method = match mode {
        Mode::Owned => quote!(decode),
        Mode::Ref => quote!(decode_ref),
    };
    let arg_ty = match mode {
        Mode::Owned => quote!(dreamvm_nif::TermRef<'_>),
        Mode::Ref => quote!(dreamvm_nif::TermRef<#life>),
    };

    let body = match &input.data {
        Data::Struct(s) => decode_struct_body(&container, ident, &s.fields, mode)?,
        Data::Enum(e) => {
            if container.untagged {
                decode_untagged_body(&e.variants, mode)?
            } else {
                decode_enum_body(&e.variants, mode)?
            }
        }
        Data::Union(_) => {
            return Err(syn::Error::new(
                input.span(),
                "Decode/DecodeRef cannot be derived for unions",
            ));
        }
    };
    let selected_impl = if mode == Mode::Ref {
        quote! {}
    } else {
        match &input.data {
            Data::Struct(data) if is_tuple_shaped(&container, &data.fields) => {
                selected_decode_tuple_struct_impl(
                    &container,
                    ident,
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
            )?,
            Data::Enum(data) => selected_decode_enum_impl(
                data,
                ident,
                &input.vis,
                quote!(#impl_generics),
                quote!(#ty_generics),
                quote!(#where_clause),
            )?,
            Data::Union(_) => unreachable!("unions were rejected above"),
        }
    };

    Ok(quote! {
        const _: () = {
            #[allow(unused_imports)]
            use #nif_path as dreamvm_nif;

            dreamvm_nif::__private::__dreamvm_nif_codec_boundary! {
                default {
                    impl #impl_generics #trait_path for #ident #ty_generics #where_clause {
                        fn #method(
                            __t: #arg_ty,
                        ) -> ::core::result::Result<Self, dreamvm_nif::ConvError> {
                            let __term: &dreamvm_nif::__private::Term = __t.raw();
                            #body
                        }
                    }
                }
                selected {
                    #selected_impl
                }
            }
        };
    })
}

fn selected_decode_enum_impl(
    data: &syn::DataEnum,
    ident: &Ident,
    visibility: &Visibility,
    impl_generics: TokenStream2,
    ty_generics: TokenStream2,
    where_clause: TokenStream2,
) -> syn::Result<TokenStream2> {
    if data.variants.iter().any(|variant| {
        matches!(variant.fields, Fields::Named(_))
            && parse_term_attrs(&variant.attrs).is_ok_and(|attrs| !attrs.tuple)
    }) {
        return Ok(quote! {
            compile_error!(
                "selected Decode currently requires enum data variants to use #[term(tuple)]"
            );
        });
    }
    validate_unique_variant_tags(&data.variants)?;
    let state_ident = format_ident!("__DreamvmSelectedEnumDecodeState");
    let mut state_variants = Vec::new();
    let mut begin_atom_arms = Vec::new();
    let mut begin_tuple_arms = Vec::new();
    let mut resume_arms = Vec::new();
    let mut accepted = Vec::new();

    for variant in &data.variants {
        let variant_ident = &variant.ident;
        let attrs = parse_term_attrs(&variant.attrs)?;
        let tag = attrs
            .rename
            .clone()
            .unwrap_or_else(|| inferred_wire_name(variant_ident));
        accepted.push(tag.clone());
        match &variant.fields {
            Fields::Unit => {
                begin_atom_arms.push(quote! {
                    #tag => return ::core::result::Result::Ok(
                        #state_ident::Ready(::core::option::Option::Some(Self::#variant_ident)),
                    ),
                });
            }
            Fields::Unnamed(fields) => {
                let field_types = fields
                    .unnamed
                    .iter()
                    .map(|field| &field.ty)
                    .collect::<Vec<_>>();
                let tuple_type = quote!((dreamvm_nif::__private::Atom, #(#field_types,)*));
                let bindings = (0..field_types.len())
                    .map(|index| format_ident!("__field_{index}"))
                    .collect::<Vec<_>>();
                state_variants.push(quote! {
                    #variant_ident(<#tuple_type as dreamvm_nif::Decode>::State),
                });
                begin_tuple_arms.push(quote! {
                    #tag => return <#tuple_type as dreamvm_nif::Decode>::begin_decode(
                        __document,
                        __node,
                    ).map(#state_ident::#variant_ident),
                });
                resume_arms.push(quote! {
                    #state_ident::#variant_ident(__child) => {
                        match <#tuple_type as dreamvm_nif::Decode>::resume_decode(
                            __child,
                            __document,
                            __work_budget,
                        ) {
                            dreamvm_nif::SelectedDecodeProgress::Pending { work_charged } =>
                                dreamvm_nif::SelectedDecodeProgress::Pending { work_charged },
                            dreamvm_nif::SelectedDecodeProgress::NeedCapacity {
                                work_charged,
                                additional,
                            } => dreamvm_nif::SelectedDecodeProgress::NeedCapacity {
                                work_charged,
                                additional,
                            },
                            dreamvm_nif::SelectedDecodeProgress::Failed {
                                error,
                                work_charged,
                            } => dreamvm_nif::SelectedDecodeProgress::Failed {
                                error,
                                work_charged,
                            },
                            dreamvm_nif::SelectedDecodeProgress::Ready {
                                value: (__tag, #(#bindings,)*),
                                work_charged,
                            } => {
                                if __tag.as_str() != #tag {
                                    dreamvm_nif::SelectedDecodeProgress::Failed {
                                        error: dreamvm_nif::ConvError::wrong_type(
                                            concat!("tuple tagged ", #tag),
                                            "different tuple tag",
                                        ),
                                        work_charged,
                                    }
                                } else {
                                    dreamvm_nif::SelectedDecodeProgress::Ready {
                                        value: Self::#variant_ident(#(#bindings),*),
                                        work_charged,
                                    }
                                }
                            }
                        }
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
                let tuple_type = quote!((dreamvm_nif::__private::Atom, #(#field_types,)*));
                state_variants.push(quote! {
                    #variant_ident(<#tuple_type as dreamvm_nif::Decode>::State),
                });
                begin_tuple_arms.push(quote! {
                    #tag => return <#tuple_type as dreamvm_nif::Decode>::begin_decode(
                        __document,
                        __node,
                    ).map(#state_ident::#variant_ident),
                });
                resume_arms.push(quote! {
                    #state_ident::#variant_ident(__child) => {
                        match <#tuple_type as dreamvm_nif::Decode>::resume_decode(
                            __child,
                            __document,
                            __work_budget,
                        ) {
                            dreamvm_nif::SelectedDecodeProgress::Pending { work_charged } =>
                                dreamvm_nif::SelectedDecodeProgress::Pending { work_charged },
                            dreamvm_nif::SelectedDecodeProgress::NeedCapacity {
                                work_charged,
                                additional,
                            } => dreamvm_nif::SelectedDecodeProgress::NeedCapacity {
                                work_charged,
                                additional,
                            },
                            dreamvm_nif::SelectedDecodeProgress::Failed {
                                error,
                                work_charged,
                            } => dreamvm_nif::SelectedDecodeProgress::Failed {
                                error,
                                work_charged,
                            },
                            dreamvm_nif::SelectedDecodeProgress::Ready {
                                value: (__tag, #(#bindings,)*),
                                work_charged,
                            } => {
                                if __tag.as_str() != #tag {
                                    dreamvm_nif::SelectedDecodeProgress::Failed {
                                        error: dreamvm_nif::ConvError::wrong_type(
                                            concat!("tuple tagged ", #tag),
                                            "different tuple tag",
                                        ),
                                        work_charged,
                                    }
                                } else {
                                    dreamvm_nif::SelectedDecodeProgress::Ready {
                                        value: Self::#variant_ident {
                                            #(#field_names: #bindings),*
                                        },
                                        work_charged,
                                    }
                                }
                            }
                        }
                    }
                });
            }
            Fields::Named(_) => unreachable!("non-tuple named variants were rejected above"),
        }
    }

    Ok(quote! {
        #[doc(hidden)]
        #visibility enum #state_ident #impl_generics #where_clause {
            Ready(::core::option::Option<#ident #ty_generics>),
            #(#state_variants)*
        }

        impl #impl_generics dreamvm_nif::Decode for #ident #ty_generics #where_clause {
            type State = #state_ident #ty_generics;

            fn begin_decode(
                __document: &dreamvm_nif::SelectedTermDocument,
                __node: dreamvm_nif::SelectedNodeId,
            ) -> ::core::result::Result<Self::State, dreamvm_nif::ConvError> {
                if let ::core::option::Option::Some(__tag) = __document.atom_name(__node) {
                    match __tag {
                        #(#begin_atom_arms)*
                        _ => {}
                    }
                }
                if let ::core::option::Option::Some(__tag_node) =
                    __document.child_at(__node, 0)
                {
                    if let ::core::option::Option::Some(__tag) =
                        __document.atom_name(__tag_node)
                    {
                        match __tag {
                            #(#begin_tuple_arms)*
                            _ => {}
                        }
                    }
                }
                ::core::result::Result::Err(dreamvm_nif::ConvError::wrong_type(
                    concat!("one of variants: ", #(#accepted, ", ",)*),
                    "unknown variant",
                ))
            }

            fn resume_decode(
                __state: &mut Self::State,
                __document: &dreamvm_nif::SelectedTermDocument,
                __work_budget: usize,
            ) -> dreamvm_nif::SelectedDecodeProgress<Self> {
                match __state {
                    #state_ident::Ready(__value) => match __value.take() {
                        ::core::option::Option::Some(value) =>
                            dreamvm_nif::SelectedDecodeProgress::Ready {
                                value,
                                work_charged: usize::from(__work_budget > 0),
                            },
                        ::core::option::Option::None =>
                            dreamvm_nif::SelectedDecodeProgress::Pending {
                                work_charged: 0,
                            },
                    },
                    #(#resume_arms),*
                }
            }
        }
    })
}

fn selected_decode_tuple_struct_impl(
    container: &TermAttrs,
    ident: &Ident,
    fields: &Fields,
    impl_generics: TokenStream2,
    ty_generics: TokenStream2,
    where_clause: TokenStream2,
) -> syn::Result<TokenStream2> {
    let tag = container
        .tag
        .clone()
        .unwrap_or_else(|| inferred_wire_name(ident));
    let field_types = fields.iter().map(|field| &field.ty).collect::<Vec<_>>();
    let tuple_type = quote!((dreamvm_nif::__private::Atom, #(#field_types,)*));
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
        impl #impl_generics dreamvm_nif::Decode for #ident #ty_generics #where_clause {
            type State = <#tuple_type as dreamvm_nif::Decode>::State;

            fn begin_decode(
                __document: &dreamvm_nif::SelectedTermDocument,
                __node: dreamvm_nif::SelectedNodeId,
            ) -> ::core::result::Result<Self::State, dreamvm_nif::ConvError> {
                <#tuple_type as dreamvm_nif::Decode>::begin_decode(__document, __node)
            }

            fn resume_decode(
                __state: &mut Self::State,
                __document: &dreamvm_nif::SelectedTermDocument,
                __work_budget: usize,
            ) -> dreamvm_nif::SelectedDecodeProgress<Self> {
                match <#tuple_type as dreamvm_nif::Decode>::resume_decode(
                    __state,
                    __document,
                    __work_budget,
                ) {
                    dreamvm_nif::SelectedDecodeProgress::Pending { work_charged } =>
                        dreamvm_nif::SelectedDecodeProgress::Pending { work_charged },
                    dreamvm_nif::SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    } => dreamvm_nif::SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    },
                    dreamvm_nif::SelectedDecodeProgress::Failed {
                        error,
                        work_charged,
                    } => dreamvm_nif::SelectedDecodeProgress::Failed {
                        error,
                        work_charged,
                    },
                    dreamvm_nif::SelectedDecodeProgress::Ready {
                        value: (__tag, #(#value_bindings,)*),
                        work_charged,
                    } => {
                        if __tag.as_str() != #tag {
                            return dreamvm_nif::SelectedDecodeProgress::Failed {
                                error: dreamvm_nif::ConvError::wrong_type(
                                    concat!("tuple tagged ", #tag),
                                    "different tuple tag",
                                ),
                                work_charged,
                            };
                        }
                        dreamvm_nif::SelectedDecodeProgress::Ready {
                            value: #constructor,
                            work_charged,
                        }
                    }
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
) -> syn::Result<TokenStream2> {
    let Fields::Named(named) = fields else {
        unreachable!("map-shaped structs always have named fields")
    };
    validate_unique_map_fields(&named.named)?;
    let state_ident = format_ident!("__DreamvmSelectedMapDecodeState");
    let field_count = named.named.len();
    let mut wire_names = Vec::new();
    let mut decoder_types = Vec::new();
    let mut field_types = Vec::new();
    let mut field_idents = Vec::new();
    let mut field_steps = Vec::new();

    for (index, field) in named.named.iter().enumerate() {
        let tuple_index = syn::Index::from(index);
        let field_ident = field.ident.as_ref().expect("named field");
        let attrs = parse_term_attrs(&field.attrs)?;
        let wire_name = attrs
            .rename
            .unwrap_or_else(|| inferred_wire_name(field_ident));
        let optional_inner = option_inner(&field.ty);
        let decoder_ty = optional_inner.unwrap_or(&field.ty);
        wire_names.push(wire_name.clone());
        decoder_types.push(decoder_ty.clone());
        field_types.push(field.ty.clone());
        field_idents.push(field_ident.clone());

        let missing = if optional_inner.is_some() {
            quote! {
                __state.values.#tuple_index = ::core::option::Option::Some(
                    ::core::option::Option::None,
                );
                __state.phase += 1;
                __work_charged += 1;
                continue;
            }
        } else if attrs.default {
            quote! {
                __state.values.#tuple_index = ::core::option::Option::Some(
                    ::core::default::Default::default(),
                );
                __state.phase += 1;
                __work_charged += 1;
                continue;
            }
        } else {
            quote! {
                return dreamvm_nif::SelectedDecodeProgress::Failed {
                    error: dreamvm_nif::ConvError::wrong_type(
                        concat!("map field ", #wire_name),
                        "missing key",
                    ),
                    work_charged: __work_charged,
                };
            }
        };
        let ready_value = if optional_inner.is_some() {
            quote!(::core::option::Option::Some(__value))
        } else {
            quote!(__value)
        };
        field_steps.push(quote! {
            if __state.phase == #index {
                let ::core::option::Option::Some(__node) = __state.nodes[#index] else {
                    #missing
                };
                if __state.states.#tuple_index.is_none() {
                    match <#decoder_ty as dreamvm_nif::Decode>::begin_decode(
                        __document,
                        __node,
                    ) {
                        ::core::result::Result::Ok(__child) => {
                            __state.states.#tuple_index = ::core::option::Option::Some(__child);
                        }
                        ::core::result::Result::Err(__error) => {
                            return dreamvm_nif::SelectedDecodeProgress::Failed {
                                error: __error,
                                work_charged: __work_charged,
                            };
                        }
                    }
                }
                let __remaining = __work_budget - __work_charged;
                match <#decoder_ty as dreamvm_nif::Decode>::resume_decode(
                    __state.states.#tuple_index
                        .as_mut()
                        .expect("selected map field decoder"),
                    __document,
                    __remaining,
                ) {
                    dreamvm_nif::SelectedDecodeProgress::Pending { work_charged } => {
                        __work_charged += work_charged;
                        return dreamvm_nif::SelectedDecodeProgress::Pending {
                            work_charged: __work_charged,
                        };
                    }
                    dreamvm_nif::SelectedDecodeProgress::NeedCapacity {
                        work_charged,
                        additional,
                    } => {
                        __work_charged += work_charged;
                        return dreamvm_nif::SelectedDecodeProgress::NeedCapacity {
                            work_charged: __work_charged,
                            additional,
                        };
                    }
                    dreamvm_nif::SelectedDecodeProgress::Ready {
                        value: __value,
                        work_charged,
                    } => {
                        __work_charged += work_charged;
                        __state.values.#tuple_index = ::core::option::Option::Some(#ready_value);
                        __state.states.#tuple_index = ::core::option::Option::None;
                        __state.phase += 1;
                    }
                    dreamvm_nif::SelectedDecodeProgress::Failed {
                        error,
                        work_charged,
                    } => {
                        __work_charged += work_charged;
                        return dreamvm_nif::SelectedDecodeProgress::Failed {
                            error,
                            work_charged: __work_charged,
                        };
                    }
                }
            }
        });
    }

    let scan_arms = wire_names.iter().enumerate().map(|(index, wire_name)| {
        quote!(#wire_name => __state.nodes[#index] = ::core::option::Option::Some(__value_node),)
    });
    let value_fields = field_idents.iter().enumerate().map(|(index, field_ident)| {
        let tuple_index = syn::Index::from(index);
        quote!(#field_ident: __state.values.#tuple_index.take().expect("decoded map field"))
    });
    let state_tuple = if field_count == 0 {
        quote!(())
    } else {
        quote!((#(::core::option::Option<<#decoder_types as dreamvm_nif::Decode>::State>,)*))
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
            <#decoder_types as dreamvm_nif::Decode>::State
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
            node: dreamvm_nif::SelectedNodeId,
            pair_count: usize,
            pair_index: usize,
            nodes: [::core::option::Option<dreamvm_nif::SelectedNodeId>; #field_count],
            phase: usize,
            states: #state_tuple,
            values: #value_tuple,
        }

        impl #impl_generics dreamvm_nif::Decode for #ident #ty_generics #where_clause {
            type State = #state_ident #ty_generics;

            fn begin_decode(
                __document: &dreamvm_nif::SelectedTermDocument,
                __node: dreamvm_nif::SelectedNodeId,
            ) -> ::core::result::Result<Self::State, dreamvm_nif::ConvError> {
                let __pair_count = __document.map_pair_count(__node).ok_or_else(||
                    dreamvm_nif::ConvError::wrong_type("map", "different term family")
                )?;
                ::core::result::Result::Ok(#state_ident {
                    node: __node,
                    pair_count: __pair_count,
                    pair_index: 0,
                    nodes: [::core::option::Option::None; #field_count],
                    phase: 0,
                    states: #state_init,
                    values: #value_init,
                })
            }

            fn resume_decode(
                __state: &mut Self::State,
                __document: &dreamvm_nif::SelectedTermDocument,
                __work_budget: usize,
            ) -> dreamvm_nif::SelectedDecodeProgress<Self> {
                let mut __work_charged = 0usize;
                while __work_charged < __work_budget {
                    if __state.pair_index < __state.pair_count {
                        let __key_node = match __document.child_at(
                            __state.node,
                            __state.pair_index * 2,
                        ) {
                            ::core::option::Option::Some(node) => node,
                            ::core::option::Option::None => return
                                dreamvm_nif::SelectedDecodeProgress::Failed {
                                    error: dreamvm_nif::ConvError::wrong_type(
                                        "complete map",
                                        "missing key",
                                    ),
                                    work_charged: __work_charged,
                                },
                        };
                        let __value_node = match __document.child_at(
                            __state.node,
                            __state.pair_index * 2 + 1,
                        ) {
                            ::core::option::Option::Some(node) => node,
                            ::core::option::Option::None => return
                                dreamvm_nif::SelectedDecodeProgress::Failed {
                                    error: dreamvm_nif::ConvError::wrong_type(
                                        "complete map",
                                        "missing value",
                                    ),
                                    work_charged: __work_charged,
                                },
                        };
                        let ::core::option::Option::Some(__key) =
                            __document.atom_name(__key_node)
                        else {
                            return dreamvm_nif::SelectedDecodeProgress::Failed {
                                error: dreamvm_nif::ConvError::wrong_type(
                                    "atom map key",
                                    "non-atom map key",
                                ),
                                work_charged: __work_charged,
                            };
                        };
                        match __key {
                            #(#scan_arms)*
                            _ => {}
                        }
                        __state.pair_index += 1;
                        __work_charged += 1;
                        continue;
                    }

                    #(#field_steps)*

                    if __state.phase == #field_count {
                        return dreamvm_nif::SelectedDecodeProgress::Ready {
                            value: Self { #(#value_fields),* },
                            work_charged: __work_charged,
                        };
                    }
                }
                dreamvm_nif::SelectedDecodeProgress::Pending {
                    work_charged: __work_charged,
                }
            }
        }
    })
}

fn decode_struct_body(
    container: &TermAttrs,
    ident: &Ident,
    fields: &Fields,
    mode: Mode,
) -> syn::Result<TokenStream2> {
    if is_tuple_shaped(container, fields) {
        // Tagged tuple: slot 0 is the tag, fields start at slot 1.
        let tag = container
            .tag
            .clone()
            .unwrap_or_else(|| inferred_wire_name(ident));
        let arity = fields.len() + 1;
        let elem_helper = mode.elem_helper();
        let mut inits = Vec::new();
        for (i, f) in fields.iter().enumerate() {
            let pos = i + 1;
            let dec = quote! { dreamvm_nif::__private::#elem_helper(__elems, #pos)? };
            match &f.ident {
                Some(id) => inits.push(quote!( #id: #dec )),
                None => inits.push(dec),
            }
        }
        let ctor = match fields {
            Fields::Named(_) => quote!( Self { #(#inits),* } ),
            Fields::Unnamed(_) => quote!( Self( #(#inits),* ) ),
            Fields::Unit => quote!(Self),
        };
        Ok(quote! {
            let __elems = dreamvm_nif::__private::tuple_of_arity(__term, #arity)?;
            if dreamvm_nif::__private::tag_name(&__elems[0])
                != ::core::option::Option::Some(#tag)
            {
                return ::core::result::Result::Err(
                    dreamvm_nif::__private::wrong_tag(__term, #tag),
                );
            }
            ::core::result::Result::Ok(#ctor)
        })
    } else {
        // struct -> map (default), with Option absent-key tolerance.
        let Fields::Named(named) = fields else {
            unreachable!("non-tuple-shaped structs always have named fields")
        };
        validate_unique_map_fields(&named.named)?;
        let mut inits = Vec::new();
        for f in fields {
            let id = f.ident.as_ref().unwrap();
            let attrs = parse_term_attrs(&f.attrs)?;
            let key = attrs.rename.unwrap_or_else(|| inferred_wire_name(id));
            let getter = if option_inner(&f.ty).is_some() {
                let helper = mode.opt_helper();
                quote! { dreamvm_nif::__private::#helper(__term, #key)? }
            } else if attrs.default {
                let helper = mode.default_helper();
                quote! { dreamvm_nif::__private::#helper(__term, #key)? }
            } else {
                let helper = mode.req_helper();
                quote! { dreamvm_nif::__private::#helper(__term, #key)? }
            };
            inits.push(quote!( #id: #getter ));
        }
        Ok(quote! {
            dreamvm_nif::__private::validate_struct_map(__term)?;
            ::core::result::Result::Ok(Self { #(#inits),* })
        })
    }
}

fn decode_enum_body(
    variants: &syn::punctuated::Punctuated<syn::Variant, syn::Token![,]>,
    mode: Mode,
) -> syn::Result<TokenStream2> {
    validate_unique_variant_tags(variants)?;
    let elem_helper = mode.elem_helper();
    let req_helper = mode.req_helper();
    let default_helper = mode.default_helper();
    let mut unit_arms = Vec::new();
    let mut tuple_arms = Vec::new();
    let mut variant_tags = Vec::new();

    for v in variants {
        let vid = &v.ident;
        let vattrs = parse_term_attrs(&v.attrs)?;
        let tag = vattrs
            .rename
            .clone()
            .unwrap_or_else(|| inferred_wire_name(vid));
        variant_tags.push(tag.clone());

        match &v.fields {
            Fields::Unit => unit_arms.push(quote! {
                #tag => return ::core::result::Result::Ok(Self::#vid),
            }),
            Fields::Unnamed(unnamed) => {
                let n = unnamed.unnamed.len();
                let arity = n + 1;
                let inits = (0..n).map(|i| {
                    let idx = i + 1;
                    quote! {
                        dreamvm_nif::__private::#elem_helper(__elems, #idx)
                            .map_err(|error| error.at_field(#tag))?
                    }
                });
                tuple_arms.push(quote! {
                    #tag => {
                        let __elems =
                            dreamvm_nif::__private::tuple_of_arity(__term, #arity)
                                .map_err(|error| error.at_field(#tag))?;
                        return ::core::result::Result::Ok(Self::#vid( #(#inits),* ));
                    }
                });
            }
            Fields::Named(named) => {
                if vattrs.tuple {
                    let n = named.named.len();
                    let arity = n + 1;
                    let inits = named.named.iter().enumerate().map(|(i, f)| {
                        let id = f.ident.as_ref().unwrap();
                        let idx = i + 1;
                        quote! {
                            #id: dreamvm_nif::__private::#elem_helper(__elems, #idx)
                                .map_err(|error| error.at_field(#tag))?
                        }
                    });
                    tuple_arms.push(quote! {
                        #tag => {
                            let __elems =
                                dreamvm_nif::__private::tuple_of_arity(__term, #arity)
                                    .map_err(|error| error.at_field(#tag))?;
                            return ::core::result::Result::Ok(Self::#vid { #(#inits),* });
                        }
                    });
                } else {
                    validate_unique_map_fields(&named.named)?;
                    let mut inits = Vec::new();
                    for f in &named.named {
                        let id = f.ident.as_ref().unwrap();
                        let fattrs = parse_term_attrs(&f.attrs)?;
                        let key = fattrs.rename.unwrap_or_else(|| inferred_wire_name(id));
                        let getter = if option_inner(&f.ty).is_some() {
                            let opt_helper = mode.opt_helper();
                            quote! {
                                dreamvm_nif::__private::#opt_helper(__payload, #key)
                                    .map_err(|error| error.at_field(#tag))?
                            }
                        } else if fattrs.default {
                            quote! {
                                dreamvm_nif::__private::#default_helper(__payload, #key)
                                    .map_err(|error| error.at_field(#tag))?
                            }
                        } else {
                            quote! {
                                dreamvm_nif::__private::#req_helper(__payload, #key)
                                    .map_err(|error| error.at_field(#tag))?
                            }
                        };
                        inits.push(quote!( #id: #getter ));
                    }
                    tuple_arms.push(quote! {
                        #tag => {
                            let __elems =
                                dreamvm_nif::__private::tuple_of_arity(__term, 2usize)
                                    .map_err(|error| error.at_field(#tag))?;
                            let __payload = &__elems[1];
                            dreamvm_nif::__private::validate_struct_map(__payload)
                                .map_err(|error| error.at_field(#tag))?;
                            return ::core::result::Result::Ok(Self::#vid { #(#inits),* });
                        }
                    });
                }
            }
        }
    }

    Ok(quote! {
        // Unit variants arrive as a bare atom.
        if let ::core::option::Option::Some(__tag) =
            dreamvm_nif::__private::tag_name(__term)
        {
            match __tag {
                #(#unit_arms)*
                _ => {}
            }
        }
        // Non-unit variants arrive as {tag, ..}.
        if let ::core::option::Option::Some(__tag) =
            dreamvm_nif::__private::tuple_tag(__term)
        {
            match __tag {
                #(#tuple_arms)*
                _ => {}
            }
        }
        ::core::result::Result::Err(
            dreamvm_nif::__private::unknown_variant(
                __term,
                &[#(#variant_tags),*],
            ),
        )
    })
}

fn decode_untagged_body(
    variants: &syn::punctuated::Punctuated<syn::Variant, syn::Token![,]>,
    mode: Mode,
) -> syn::Result<TokenStream2> {
    let mut tries = Vec::new();
    let mut variant_names = Vec::new();
    for v in variants {
        let vid = &v.ident;
        let variant_name = inferred_wire_name(vid);
        variant_names.push(variant_name);
        let Fields::Unnamed(unnamed) = &v.fields else {
            return Err(syn::Error::new_spanned(
                vid,
                "`#[term(untagged)]` variants must be newtype (exactly one \
                 unnamed field), e.g. `Plan(PlanRoute)`: the wire term is \
                 decoded structurally into the inner type, so there is nothing \
                 to name.",
            ));
        };
        if unnamed.unnamed.len() != 1 {
            return Err(syn::Error::new_spanned(
                vid,
                "`#[term(untagged)]` variants must have exactly one field",
            ));
        }
        let ty = &unnamed.unnamed[0].ty;
        // First-match structural decode in declaration order (02 / 04).
        let dec = mode.field_decode(ty, quote!(__t));
        tries.push(quote! {
            if let ::core::result::Result::Ok(__v) = #dec {
                return ::core::result::Result::Ok(Self::#vid(__v));
            }
        });
    }
    Ok(quote! {
        #(#tries)*
        ::core::result::Result::Err(
            dreamvm_nif::__private::unknown_variant(
                __term,
                &[#(#variant_names),*],
            ),
        )
    })
}

// ===========================================================================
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
// #[beam_module("Elixir.Mod")] + #[import] / #[import(inline)]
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
// - `#[import(inline)]` and `eval` are mutually exclusive execution modes.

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
            fns.push(content.parse::<ForeignItemFn>()?);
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

/// Parse `#[import]` / `#[import(inline)]` and reject conflicting options.
fn parse_import_attr(attr: &syn::Attribute) -> syn::Result<bool> {
    let mut inline = false;
    let mut eval = false;
    if matches!(attr.meta, syn::Meta::Path(_)) {
        return Ok(false); // bare #[import] uses isolated evaluation
    }
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("inline") {
            inline = true;
            Ok(())
        } else if meta.path.is_ident("eval") {
            eval = true;
            Ok(())
        } else {
            Err(meta.error(
                "unknown `#[import]` option; expected `inline` (apply on the \
                 calling BEAM process) or no option (isolated evaluation)",
            ))
        }
    })?;
    if inline && eval {
        return Err(syn::Error::new_spanned(
            attr,
            "`inline` and `eval` are mutually exclusive: `inline` runs the \
             callee on the calling BEAM process, while `eval` uses a \
             crash-isolated helper",
        ));
    }
    Ok(inline)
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
/// An `#[import(inline)]` declaration generates only the declared function and
/// requires an `EnvImportHost`, so it can run on the calling BEAM process.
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
                     or `#[import(inline)]`",
            )
        })?;
        if let Some(duplicate) = import_attrs.next() {
            return Err(syn::Error::new_spanned(
                duplicate,
                "duplicate `#[import]` attribute on one function",
            ));
        }
        let inline = parse_import_attr(import_attr)?;
        check_import_signature(f)?;

        let fn_name = &f.sig.ident;
        let rust_fn_name = fn_name.unraw();
        let blocking_fn_name = format_ident!("{}_blocking", rust_fn_name);
        let fiber_fn_name = format_ident!("{}_fiber", rust_fn_name);
        if !inline {
            for generated_name in [&blocking_fn_name, &fiber_fn_name] {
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
        let arity_usize = args.len();

        let arg_decls: Vec<_> = args
            .iter()
            .map(|pt| {
                let pat = &pt.pat;
                let ty = &pt.ty;
                quote!( #pat: #ty )
            })
            .collect();
        let arg_encodes: Vec<_> = args
            .iter()
            .map(|pt| {
                let pat = &pt.pat;
                quote!( dreamvm_nif::__private::encode_owned(#pat) )
            })
            .collect();
        let selected_arg_sources: Vec<_> = args
            .iter()
            .map(|pt| {
                let pat = &pt.pat;
                quote! { dreamvm_nif::SelectedEncodeSource::from_owned(#pat) }
            })
            .collect();
        let selected_arg_recipes: Vec<_> = args
            .iter()
            .map(|pt| {
                let pat = &pt.pat;
                quote! {
                    dreamvm_nif::SelectedEncodeRecipe::try_from_owned(#pat)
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
                inline: #inline,
            }
        };

        let wrapper = if inline {
            quote! {
                dreamvm_nif::__dreamvm_nif_codec_boundary! {
                    default {
                #(#fn_docs)*
                #fn_vis fn #fn_name<__H: dreamvm_nif::imports::InlineImportHost>(
                    host: &__H,
                    #(#arg_decls),*
                ) -> ::core::result::Result<#ok_ty, dreamvm_nif::ImportError> {
                    let __args: [dreamvm_nif::__private::Term; #arity_usize] =
                        [ #(#arg_encodes),* ];
                    dreamvm_nif::imports::invoke_inline_and_decode(
                        host,
                        &#reg_name,
                        &__args,
                    )
                }
                    }
                    selected {}
                }
            }
        } else {
            let blocking_arg_decls = arg_decls.clone();
            let blocking_arg_encodes = arg_encodes.clone();
            let fiber_arg_decls = arg_decls.clone();
            let fiber_arg_encodes = arg_encodes.clone();
            quote! {
                dreamvm_nif::__dreamvm_nif_codec_boundary! {
                    default {
                #(#fn_docs)*
                #[doc = ""]
                #[doc = "The timeout bounds VM execution and the reply wait. Dropping the future cancels the isolated helper process."]
                #fn_vis async fn #fn_name<__H: dreamvm_nif::imports::AsyncImportHost>(
                    host: &__H,
                    #(#arg_decls,)*
                    __timeout: ::core::time::Duration,
                ) -> ::core::result::Result<#ok_ty, dreamvm_nif::ImportError> {
                    let __args: ::std::vec::Vec<dreamvm_nif::OwnedTerm> =
                        ::std::vec![ #(
                            dreamvm_nif::OwnedTerm::from_raw(&#arg_encodes)
                        ),* ];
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
                    let __args: [dreamvm_nif::__private::Term; #arity_usize] =
                        [ #(#blocking_arg_encodes),* ];
                    dreamvm_nif::imports::invoke_and_decode(
                        host,
                        &#reg_name,
                        &__args,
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
                    let __args: ::std::vec::Vec<dreamvm_nif::OwnedTerm> =
                        ::std::vec![ #(
                            dreamvm_nif::OwnedTerm::from_raw(&#fiber_arg_encodes)
                        ),* ];
                    dreamvm_nif::imports::invoke_and_decode_fiber(
                        host,
                        &#reg_name,
                        __args,
                        __timeout,
                    )
                }
                    }
                    selected {
                #(#fn_docs)*
                #[doc = ""]
                #[doc = "The timeout bounds VM execution and the reply wait. Dropping the future cancels the isolated helper process."]
                #fn_vis async fn #fn_name<__H: dreamvm_nif::imports::AsyncImportHost>(
                    host: &__H,
                    #(#arg_decls,)*
                    __timeout: ::core::time::Duration,
                ) -> ::core::result::Result<#ok_ty, dreamvm_nif::ImportError> {
                    let __args: ::std::vec::Vec<dreamvm_nif::SelectedEncodeSource> =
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
                    let __args: ::std::vec::Vec<dreamvm_nif::SelectedEncodeSource> =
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
                    let __args: ::std::vec::Vec<dreamvm_nif::SelectedEncodeRecipe> =
                        ::std::vec![ #(#selected_arg_recipes),* ];
                    dreamvm_nif::imports::invoke_and_decode_fiber(
                        host,
                        &#reg_name,
                        __args,
                        __timeout,
                    )
                }
                    }
                }
            }
        };

        if inline {
            items.push(quote! {
                dreamvm_nif::__dreamvm_nif_codec_boundary! {
                    default {
                        #[allow(non_upper_case_globals)]
                        static #reg_name: dreamvm_nif::imports::BeamImportRegistration = #reg_init;

                        dreamvm_nif::inventory::submit! { #reg_init }

                        #wrapper
                    }
                    selected {}
                }
            });
        } else {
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

// ---------------------------------------------------------------------------
// #[app_env] -- typed application:get_env accessors
// ---------------------------------------------------------------------------
//
// The config twin of #[beam_module]. The grammar mirrors it:
//
//     #[app_env("skutter")]
//     mod config {
//         #[env]              fn pool_size() -> u32;    // inferred wire name
//         #[env("db_url")]    fn database() -> String;  // explicit key
//     }
//
// Each accessor is body-less, takes no args (a config read has no arguments --
// the KEY is the input), and declares its decoded type as a bare return type.
// The expansion preserves each declaration's visibility and documentation,
// adding the host parameter and `Result<T, AppEnvError>`. Like #[import] inside
// #[beam_module], #[env] is an inert helper #[app_env] parses, not a separate
// proc-macro.

/// `#[app_env("app")]` on a `mod` of `#[env]` accessor signatures.
///
/// The generated module and accessors keep their declared visibility and
/// documentation. Each accessor takes the current environment host and returns
/// `Result<T, AppEnvError>`, where `T` is its declared return type. The macro
/// also registers the application and key for boot diagnostics; registration
/// statics remain private.
#[proc_macro_attribute]
pub fn app_env(attr: TokenStream, item: TokenStream) -> TokenStream {
    let lit = parse_macro_input!(attr as LitStr);
    let module = parse_macro_input!(item as BeamModule);
    expand_app_env(lit, module, ExpansionTarget::Component)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[doc(hidden)]
#[proc_macro_attribute]
pub fn native_app_env(attr: TokenStream, item: TokenStream) -> TokenStream {
    let lit = parse_macro_input!(attr as LitStr);
    let module = parse_macro_input!(item as BeamModule);
    expand_app_env(lit, module, ExpansionTarget::NativeFacade)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn validate_app_string(lit: &LitStr) -> syn::Result<()> {
    if is_valid_atom(&lit.value()) {
        Ok(())
    } else {
        Err(syn::Error::new_spanned(
            lit,
            format!(
                "invalid application name {:?}: expected a lowercase Erlang atom \
                 (`my_app`, `kernel`)",
                lit.value()
            ),
        ))
    }
}

/// A lowercase Erlang atom (`my_app`, `a@b`). An application name and an env
/// key are both atoms, never an Elixir dotted module; both are minted
/// host-side, so a malformed name is caught at compile time, not at the first
/// read.
fn is_valid_atom(s: &str) -> bool {
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_lowercase())
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@')
}

/// Parse `#[env]` (canonical wire name) or `#[env("key")]` (explicit key).
fn parse_env_attr(attr: &syn::Attribute, fn_name: &str) -> syn::Result<String> {
    match &attr.meta {
        syn::Meta::Path(_) => Ok(fn_name.to_string()),
        syn::Meta::List(_) => {
            let key: LitStr = attr.parse_args()?;
            if is_valid_atom(&key.value()) {
                Ok(key.value())
            } else {
                Err(syn::Error::new_spanned(
                    &key,
                    format!(
                        "invalid env key {:?}: expected a lowercase Erlang atom",
                        key.value()
                    ),
                ))
            }
        }
        syn::Meta::NameValue(nv) => Err(syn::Error::new_spanned(
            nv,
            "`#[env]` takes a key string (`#[env(\"key\")]`) or nothing (key = \
             function name), not `name = value`",
        )),
    }
}

fn check_env_signature(f: &ForeignItemFn) -> syn::Result<()> {
    let sig = &f.sig;
    if let Some(a) = &sig.asyncness {
        return Err(syn::Error::new_spanned(
            a,
            "app-env accessors cannot be `async`: a config read is a synchronous \
             `application:get_env`.",
        ));
    }
    if let Some(rcv) = sig.receiver() {
        return Err(syn::Error::new_spanned(
            rcv,
            "app-env accessors cannot take `self`: declare a free function.",
        ));
    }
    if !sig.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &sig.generics,
            "app-env accessors cannot be generic.",
        ));
    }
    if let Some(arg) = sig.inputs.iter().next() {
        return Err(syn::Error::new_spanned(
            arg,
            "app-env accessors take no arguments: the config KEY is the input, \
             declared on `#[env(\"key\")]` (or the function name). The generated \
             accessor takes only the host.",
        ));
    }
    Ok(())
}

/// The decoded value type of an accessor: a bare return type `-> T`. A missing
/// return type is an error (a config read must produce a value to decode into).
fn env_return_type(f: &ForeignItemFn) -> syn::Result<&Type> {
    match &f.sig.output {
        ReturnType::Type(_, ty) => {
            if let Type::Path(path) = ty.as_ref()
                && path
                    .path
                    .segments
                    .last()
                    .is_some_and(|segment| segment.ident == "Result")
            {
                return Err(syn::Error::new_spanned(
                    ty,
                    "an app-env accessor declares the value type, not its boundary error; use `-> T` and handle the generated `Result<T, AppEnvError>`",
                ));
            }
            Ok(ty)
        }
        ReturnType::Default => Err(syn::Error::new_spanned(
            &f.sig,
            "an app-env accessor must declare its decoded type (`-> u32`): the \
             read has no meaning without a target type to decode into.",
        )),
    }
}

fn expand_app_env(
    lit: LitStr,
    module: BeamModule,
    target: ExpansionTarget,
) -> syn::Result<TokenStream2> {
    validate_app_string(&lit)?;
    let nif_path = sdk_component_path(SdkComponent::Nif, target);
    let app_str = lit.value();
    let mod_attrs = &module.attrs;
    let mod_name = &module.name;
    let mod_vis = &module.vis;

    let mut items = Vec::new();
    let mut declared_keys = std::collections::HashSet::new();
    for f in &module.fns {
        let mut env_attrs = f
            .attrs
            .iter()
            .filter(|attribute| attribute.path().is_ident("env"));
        let env_attr = env_attrs.next().ok_or_else(|| {
            syn::Error::new_spanned(
                &f.sig.ident,
                "every function inside `#[app_env]` must carry `#[env]` or \
                     `#[env(\"key\")]`",
            )
        })?;
        if let Some(duplicate) = env_attrs.next() {
            return Err(syn::Error::new_spanned(
                duplicate,
                "duplicate `#[env]` attribute on one function",
            ));
        }
        let fn_name = &f.sig.ident;
        let fn_vis = &f.vis;
        let fn_docs = f.attrs.iter().filter(|attr| attr.path().is_ident("doc"));
        let fn_str = rust_identifier(fn_name);
        let key = parse_env_attr(env_attr, &inferred_wire_name(fn_name))?;
        if !declared_keys.insert(key.clone()) {
            return Err(syn::Error::new_spanned(
                fn_name,
                format!(
                    "more than one app-env accessor uses the BEAM key `{key}`; give each accessor a unique explicit `#[env(\"...\")]` key"
                ),
            ));
        }
        check_env_signature(f)?;
        let ty = env_return_type(f)?;
        reject_ambiguous_byte_list(ty, "typed app-env return", "decodes")?;
        let type_name = quote!(#ty).to_string();

        let reg_name = format_ident!("{}_APP_ENV", fn_str.to_uppercase());
        let reg_init = quote! {
            dreamvm_nif::app_env::AppEnvRegistration {
                app: #app_str,
                key: #key,
                type_name: #type_name,
            }
        };

        let accessor = match target {
            ExpansionTarget::Component => quote! {
                #(#fn_docs)*
                #fn_vis fn #fn_name<__H: dreamvm_nif::app_env::AppEnvHost>(
                    host: &__H,
                ) -> ::core::result::Result<#ty, dreamvm_nif::app_env::AppEnvError> {
                    dreamvm_nif::app_env::read_and_decode(host, &#reg_name)
                }
            },
            ExpansionTarget::NativeFacade => {
                let facade = native_facade_path();
                quote! {
                    #(#fn_docs)*
                    #fn_vis fn #fn_name(
                        env: &mut dyn #facade::env::EnvOps,
                    ) -> ::core::result::Result<#ty, dreamvm_nif::app_env::AppEnvError> {
                        #facade::__private::read_app_env(env, &#reg_name)
                    }
                }
            }
        };

        items.push(quote! {
            #[allow(non_upper_case_globals)]
            static #reg_name: dreamvm_nif::app_env::AppEnvRegistration = #reg_init;

            dreamvm_nif::inventory::submit! { #reg_init }

            #accessor
        });
    }

    Ok(quote! {
        #(#mod_attrs)*
        #mod_vis mod #mod_name {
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
}
