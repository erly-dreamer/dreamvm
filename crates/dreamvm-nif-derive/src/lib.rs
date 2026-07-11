//! `#[derive(FromTerm, IntoTerm)]` for `dreamvm-nif` (ADR 0025, NIF-2).
//!
//! Container shapes:
//!
//! - **struct with named fields**: default map-shaped (`#{field => value}`);
//!   `#[term(tuple)]` -> positional tuple; `#[term(record = "name")]` ->
//!   tagged record tuple `{name, f0, f1, ...}`.
//! - **tuple struct**: positional tuple by default.
//! - **enum**: tagged-tuple. Unit variant -> a bare atom; tuple variant ->
//!   `{tag, f0, ...}`; struct variant -> `{tag, #{..}}` (map payload), or
//!   `{tag, f0, ...}` with `#[term(tuple)]` on the variant.
//!
//! Field / variant `#[term(...)]` overrides: `rename = "erl_name"` (map key or
//! variant tag), `default` (missing map key -> `Default::default()`).
//!
//! The generated decode compares atom tags/keys by **string content** (via the
//! `dreamvm_nif::__private` helpers), so it never interns -- the NIF-2
//! atom-safety invariant holds in generated code exactly as in the hand impls.

use proc_macro::TokenStream;
use quote::quote;
use syn::{Data, DeriveInput, Fields, parse_macro_input, spanned::Spanned};

/// Parsed `#[term(...)]` options on a container, field, or variant.
#[derive(Default)]
struct TermAttrs {
    rename: Option<String>,
    record: Option<String>,
    tuple: bool,
    default: bool,
}

fn parse_term_attrs(attrs: &[syn::Attribute]) -> syn::Result<TermAttrs> {
    let mut out = TermAttrs::default();
    for attr in attrs {
        if !attr.path().is_ident("term") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("tuple") {
                out.tuple = true;
            } else if meta.path.is_ident("default") {
                out.default = true;
            } else if meta.path.is_ident("rename") {
                out.rename = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else if meta.path.is_ident("record") {
                out.record = Some(meta.value()?.parse::<syn::LitStr>()?.value());
            } else {
                return Err(meta.error("unknown #[term(...)] option"));
            }
            Ok(())
        })?;
    }
    Ok(out)
}

/// `Ping` -> `ping`, `DataFrame` -> `data_frame`. Acronyms split per-letter
/// (`TCP` -> `t_c_p`); use `#[term(rename = "...")]` to override.
fn to_snake_case(s: &str) -> String {
    let mut out = String::new();
    for (i, ch) in s.char_indices() {
        if ch.is_uppercase() {
            if i != 0 {
                out.push('_');
            }
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// Derive `IntoTerm`: encode this type into a `Term`. See the crate docs for
/// the container/field/variant `#[term(...)]` options.
#[proc_macro_derive(IntoTerm, attributes(term))]
pub fn derive_into_term(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_into_term(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive `FromTerm`: decode this type out of a borrowed `Term`. See the crate
/// docs for the container/field/variant `#[term(...)]` options.
#[proc_macro_derive(FromTerm, attributes(term))]
pub fn derive_from_term(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_from_term(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// `#[resource]` / `#[resource(name = "...")]`: mark a type as a NIF resource
/// so it is counted by `dreamvm:resource_info` (NIF-3).
///
/// Generates the mechanical [`NifResource`] impl -- the reported name (default:
/// snake_case of the type ident; override with `name = "..."`) and a private
/// per-type live-instance counter -- and submits a `ResourceTypeInfo` so the
/// type shows up in `dreamvm:resource_info/0` even at zero live instances. It does
/// **not** touch the type definition and does **not** generate owner-down
/// behaviour: a resource that must clean up when its owner exits implements the
/// separate [`OnOwnerDown`] trait by hand (its body is application logic, not
/// boilerplate) and is created via `Resource::new_owned`.
///
/// Requires `dreamvm-resources` in scope (the emitted impl names
/// `::dreamvm_resources::...`); resource-holding BIF crates already depend on it.
///
/// [`NifResource`]: ../dreamvm_resources/trait.NifResource.html
/// [`OnOwnerDown`]: ../dreamvm_resources/trait.OnOwnerDown.html
#[proc_macro_attribute]
pub fn resource(attr: TokenStream, item: TokenStream) -> TokenStream {
    let input = parse_macro_input!(item as DeriveInput);
    let args = proc_macro2::TokenStream::from(attr);
    expand_resource(input, args)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_resource(
    input: DeriveInput,
    args: proc_macro2::TokenStream,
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

    // Parse the optional `name = "..."`; default to snake_case(ident).
    let mut name: Option<String> = None;
    if !args.is_empty() {
        let parser = syn::meta::parser(|meta| {
            if meta.path.is_ident("name") {
                name = Some(meta.value()?.parse::<syn::LitStr>()?.value());
                Ok(())
            } else {
                Err(meta.error("unknown #[resource(...)] option; expected `name = \"...\"`"))
            }
        });
        syn::parse::Parser::parse2(parser, args)?;
    }
    let name = name.unwrap_or_else(|| to_snake_case(&ident.to_string()));

    Ok(quote! {
        // Re-emit the type unchanged.
        #input

        impl ::dreamvm_resources::NifResource for #ident {
            const RESOURCE_NAME: &'static str = #name;
            fn live_count() -> &'static ::std::sync::atomic::AtomicUsize {
                static COUNT: ::std::sync::atomic::AtomicUsize =
                    ::std::sync::atomic::AtomicUsize::new(0);
                &COUNT
            }
        }

        ::dreamvm_resources::inventory::submit! {
            ::dreamvm_resources::ResourceTypeInfo {
                name: #name,
                live: || ::dreamvm_resources::load_count(
                    <#ident as ::dreamvm_resources::NifResource>::live_count(),
                ),
            }
        }
    })
}

// ---------------------------------------------------------------------------
// IntoTerm
// ---------------------------------------------------------------------------

fn expand_into_term(input: DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let ident = &input.ident;
    let container = parse_term_attrs(&input.attrs)?;
    let (impl_generics, ty_generics, where_clause) = input.generics.split_for_impl();

    let body = match &input.data {
        Data::Struct(s) => into_term_struct(&container, &s.fields)?,
        Data::Enum(e) => into_term_enum(e)?,
        Data::Union(_) => {
            return Err(syn::Error::new(
                input.span(),
                "FromTerm/IntoTerm cannot be derived for unions",
            ));
        }
    };

    Ok(quote! {
        impl #impl_generics ::dreamvm_nif::IntoTerm for #ident #ty_generics #where_clause {
            fn into_term(self) -> ::dreamvm_nif::__private::Term {
                #body
            }
        }
    })
}

fn into_term_struct(
    container: &TermAttrs,
    fields: &Fields,
) -> syn::Result<proc_macro2::TokenStream> {
    match fields {
        Fields::Named(named) => {
            // Positional (tuple / record) or map-shaped.
            if container.tuple || container.record.is_some() {
                let mut elems = Vec::new();
                if let Some(tag) = &container.record {
                    elems.push(quote! { ::dreamvm_nif::__private::atom(#tag) });
                }
                for f in &named.named {
                    let id = f.ident.as_ref().unwrap();
                    elems.push(quote! { ::dreamvm_nif::__private::encode(self.#id) });
                }
                Ok(quote! { ::dreamvm_nif::__private::tuple(::std::vec![ #(#elems),* ]) })
            } else {
                let mut pairs = Vec::new();
                for f in &named.named {
                    let id = f.ident.as_ref().unwrap();
                    let attrs = parse_term_attrs(&f.attrs)?;
                    let key = attrs.rename.unwrap_or_else(|| id.to_string());
                    pairs.push(quote! {
                        (
                            ::dreamvm_nif::__private::atom(#key),
                            ::dreamvm_nif::__private::encode(self.#id),
                        )
                    });
                }
                Ok(quote! { ::dreamvm_nif::__private::map(::std::vec![ #(#pairs),* ]) })
            }
        }
        Fields::Unnamed(unnamed) => {
            let mut elems = Vec::new();
            if let Some(tag) = &container.record {
                elems.push(quote! { ::dreamvm_nif::__private::atom(#tag) });
            }
            for (i, _) in unnamed.unnamed.iter().enumerate() {
                let idx = syn::Index::from(i);
                elems.push(quote! { ::dreamvm_nif::__private::encode(self.#idx) });
            }
            Ok(quote! { ::dreamvm_nif::__private::tuple(::std::vec![ #(#elems),* ]) })
        }
        Fields::Unit => Err(syn::Error::new(
            fields.span(),
            "IntoTerm on a unit struct is not supported; use an enum unit variant or a map",
        )),
    }
}

fn into_term_enum(e: &syn::DataEnum) -> syn::Result<proc_macro2::TokenStream> {
    let mut arms = Vec::new();
    for v in &e.variants {
        let vid = &v.ident;
        let vattrs = parse_term_attrs(&v.attrs)?;
        let tag = vattrs
            .rename
            .clone()
            .unwrap_or_else(|| to_snake_case(&vid.to_string()));

        let arm = match &v.fields {
            Fields::Unit => quote! {
                Self::#vid => ::dreamvm_nif::__private::atom(#tag),
            },
            Fields::Unnamed(unnamed) => {
                let binds: Vec<_> = (0..unnamed.unnamed.len())
                    .map(|i| syn::Ident::new(&format!("f{i}"), vid.span()))
                    .collect();
                quote! {
                    Self::#vid( #(#binds),* ) => ::dreamvm_nif::__private::tuple(::std::vec![
                        ::dreamvm_nif::__private::atom(#tag),
                        #( ::dreamvm_nif::__private::encode(#binds) ),*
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
                        Self::#vid { #(#ids),* } => ::dreamvm_nif::__private::tuple(::std::vec![
                            ::dreamvm_nif::__private::atom(#tag),
                            #( ::dreamvm_nif::__private::encode(#ids) ),*
                        ]),
                    }
                } else {
                    let mut pairs = Vec::new();
                    for f in &named.named {
                        let id = f.ident.as_ref().unwrap();
                        let fattrs = parse_term_attrs(&f.attrs)?;
                        let key = fattrs.rename.unwrap_or_else(|| id.to_string());
                        pairs.push(quote! {
                            ( ::dreamvm_nif::__private::atom(#key), ::dreamvm_nif::__private::encode(#id) )
                        });
                    }
                    quote! {
                        Self::#vid { #(#ids),* } => ::dreamvm_nif::__private::tuple(::std::vec![
                            ::dreamvm_nif::__private::atom(#tag),
                            ::dreamvm_nif::__private::map(::std::vec![ #(#pairs),* ]),
                        ]),
                    }
                }
            }
        };
        arms.push(arm);
    }
    Ok(quote! { match self { #(#arms)* } })
}

// ---------------------------------------------------------------------------
// FromTerm
// ---------------------------------------------------------------------------

fn expand_from_term(input: DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let ident = &input.ident;
    let container = parse_term_attrs(&input.attrs)?;

    // Impl generics = the type's own generics plus a fresh decode lifetime.
    let mut generics = input.generics.clone();
    let lt = syn::Lifetime::new("'__t", proc_macro2::Span::call_site());
    generics.params.insert(
        0,
        syn::GenericParam::Lifetime(syn::LifetimeParam::new(lt.clone())),
    );
    let (impl_generics, _, _) = generics.split_for_impl();
    let (_, ty_generics, where_clause) = input.generics.split_for_impl();

    let body = match &input.data {
        Data::Struct(s) => from_term_struct(&container, &s.fields)?,
        Data::Enum(e) => from_term_enum(e)?,
        Data::Union(_) => {
            return Err(syn::Error::new(
                input.span(),
                "FromTerm/IntoTerm cannot be derived for unions",
            ));
        }
    };

    Ok(quote! {
        impl #impl_generics ::dreamvm_nif::FromTerm<#lt> for #ident #ty_generics #where_clause {
            fn from_term(
                term: & #lt ::dreamvm_nif::__private::Term,
            ) -> ::core::result::Result<Self, ::dreamvm_nif::TermError> {
                #body
            }
        }
    })
}

fn from_term_struct(
    container: &TermAttrs,
    fields: &Fields,
) -> syn::Result<proc_macro2::TokenStream> {
    match fields {
        Fields::Named(named) => {
            if container.tuple || container.record.is_some() {
                let n = named.named.len();
                let (arity, base) = match &container.record {
                    Some(_) => (n + 1, 1usize),
                    None => (n, 0usize),
                };
                let tag_check = container.record.as_ref().map(|tag| {
                    quote! {
                        if ::dreamvm_nif::__private::tag_name(&__elems[0]) != ::core::option::Option::Some(#tag) {
                            return ::core::result::Result::Err(::dreamvm_nif::TermError::WrongType { expected: #tag });
                        }
                    }
                });
                let inits = named.named.iter().enumerate().map(|(i, f)| {
                    let id = f.ident.as_ref().unwrap();
                    let idx = base + i;
                    quote! { #id: ::dreamvm_nif::__private::elem(__elems, #idx)? }
                });
                Ok(quote! {
                    let __elems = ::dreamvm_nif::__private::tuple_of_arity(term, #arity)?;
                    #tag_check
                    ::core::result::Result::Ok(Self { #(#inits),* })
                })
            } else {
                let mut inits = Vec::new();
                for f in &named.named {
                    let id = f.ident.as_ref().unwrap();
                    let attrs = parse_term_attrs(&f.attrs)?;
                    let key = attrs.rename.unwrap_or_else(|| id.to_string());
                    let getter = if attrs.default {
                        quote! { ::dreamvm_nif::__private::map_field_or_default(term, #key)? }
                    } else {
                        quote! { ::dreamvm_nif::__private::map_field(term, #key)? }
                    };
                    inits.push(quote! { #id: #getter });
                }
                Ok(quote! { ::core::result::Result::Ok(Self { #(#inits),* }) })
            }
        }
        Fields::Unnamed(unnamed) => {
            let n = unnamed.unnamed.len();
            let (arity, base) = match &container.record {
                Some(_) => (n + 1, 1usize),
                None => (n, 0usize),
            };
            let tag_check = container.record.as_ref().map(|tag| {
                quote! {
                    if ::dreamvm_nif::__private::tag_name(&__elems[0]) != ::core::option::Option::Some(#tag) {
                        return ::core::result::Result::Err(::dreamvm_nif::TermError::WrongType { expected: #tag });
                    }
                }
            });
            let inits = (0..n).map(|i| {
                let idx = base + i;
                quote! { ::dreamvm_nif::__private::elem(__elems, #idx)? }
            });
            Ok(quote! {
                let __elems = ::dreamvm_nif::__private::tuple_of_arity(term, #arity)?;
                #tag_check
                ::core::result::Result::Ok(Self( #(#inits),* ))
            })
        }
        Fields::Unit => Err(syn::Error::new(
            fields.span(),
            "FromTerm on a unit struct is not supported",
        )),
    }
}

fn from_term_enum(e: &syn::DataEnum) -> syn::Result<proc_macro2::TokenStream> {
    let mut unit_arms = Vec::new();
    let mut tuple_arms = Vec::new();

    for v in &e.variants {
        let vid = &v.ident;
        let vattrs = parse_term_attrs(&v.attrs)?;
        let tag = vattrs
            .rename
            .clone()
            .unwrap_or_else(|| to_snake_case(&vid.to_string()));

        match &v.fields {
            Fields::Unit => unit_arms.push(quote! {
                #tag => return ::core::result::Result::Ok(Self::#vid),
            }),
            Fields::Unnamed(unnamed) => {
                let n = unnamed.unnamed.len();
                let arity = n + 1;
                let inits = (0..n).map(|i| {
                    let idx = i + 1;
                    quote! { ::dreamvm_nif::__private::elem(__elems, #idx)? }
                });
                tuple_arms.push(quote! {
                    #tag => {
                        let __elems = ::dreamvm_nif::__private::tuple_of_arity(term, #arity)?;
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
                        quote! { #id: ::dreamvm_nif::__private::elem(__elems, #idx)? }
                    });
                    tuple_arms.push(quote! {
                        #tag => {
                            let __elems = ::dreamvm_nif::__private::tuple_of_arity(term, #arity)?;
                            return ::core::result::Result::Ok(Self::#vid { #(#inits),* });
                        }
                    });
                } else {
                    let mut inits = Vec::new();
                    for f in &named.named {
                        let id = f.ident.as_ref().unwrap();
                        let fattrs = parse_term_attrs(&f.attrs)?;
                        let key = fattrs.rename.unwrap_or_else(|| id.to_string());
                        let getter = if fattrs.default {
                            quote! { ::dreamvm_nif::__private::map_field_or_default(__payload, #key)? }
                        } else {
                            quote! { ::dreamvm_nif::__private::map_field(__payload, #key)? }
                        };
                        inits.push(quote! { #id: #getter });
                    }
                    tuple_arms.push(quote! {
                        #tag => {
                            let __elems = ::dreamvm_nif::__private::tuple_of_arity(term, 2usize)?;
                            let __payload = &__elems[1];
                            return ::core::result::Result::Ok(Self::#vid { #(#inits),* });
                        }
                    });
                }
            }
        }
    }

    Ok(quote! {
        // Unit variants arrive as a bare atom.
        if let ::core::option::Option::Some(__tag) = ::dreamvm_nif::__private::tag_name(term) {
            match __tag {
                #(#unit_arms)*
                _ => {}
            }
        }
        // Non-unit variants arrive as {tag, ..}.
        if let ::core::option::Option::Some(__tag) = ::dreamvm_nif::__private::tuple_tag(term) {
            match __tag {
                #(#tuple_arms)*
                _ => {}
            }
        }
        ::core::result::Result::Err(::dreamvm_nif::TermError::UnknownVariant)
    })
}
