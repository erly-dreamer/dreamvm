#![forbid(unsafe_code)]

//! On-demand `#[derive(Inspect)]` expansion (`SPACE_DETACHED` `HDR_FLATMAP` rendering
//! with `#[inspect(redact)]`, `#[inspect(skip)]`, and `#[inspect(rename = "...")]`).

use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::{Data, DeriveInput, Fields, Ident, spanned::Spanned};

use crate::{
    ExpansionTarget, SdkComponent, bound_codec_fields, check_atom_length, checked_wire_name,
    sdk_component_path,
};

#[derive(Default)]
struct InspectFieldAttrs {
    redact: bool,
    skip: bool,
    rename: Option<String>,
}

fn parse_inspect_field_attrs(attrs: &[syn::Attribute]) -> syn::Result<InspectFieldAttrs> {
    let mut out = InspectFieldAttrs::default();
    for attr in attrs {
        if !attr.path().is_ident("inspect") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("redact") {
                if out.redact {
                    return Err(meta.error("duplicate `redact` option"));
                }
                out.redact = true;
            } else if meta.path.is_ident("skip") {
                if out.skip {
                    return Err(meta.error("duplicate `skip` option"));
                }
                out.skip = true;
            } else if meta.path.is_ident("rename") {
                if out.rename.is_some() {
                    return Err(meta.error("duplicate `rename` option"));
                }
                let lit = meta.value()?.parse::<syn::LitStr>()?;
                check_atom_length(&lit.value(), &lit)?;
                out.rename = Some(lit.value());
            } else {
                return Err(meta.error(
                    "unknown `#[inspect(...)]` option; expected `redact`, `skip`, or `rename = \"...\"`",
                ));
            }
            Ok(())
        })?;
    }
    if out.redact && out.skip {
        return Err(syn::Error::new_spanned(
            &attrs[0],
            "`#[inspect(redact)]` and `#[inspect(skip)]` cannot be combined on the same field",
        ));
    }
    Ok(out)
}

/// Like [`parse_inspect_field_attrs`], but rejects `rename`, which never renders
/// on unnamed (tuple) fields: their elements are positional values.
fn parse_inspect_unnamed_field_attrs(attrs: &[syn::Attribute]) -> syn::Result<InspectFieldAttrs> {
    let out = parse_inspect_field_attrs(attrs)?;
    if out.rename.is_some() {
        let attr = attrs
            .iter()
            .find(|a| a.path().is_ident("inspect"))
            .expect("`rename` implies an `#[inspect(...)]` attribute");
        return Err(syn::Error::new_spanned(
            attr,
            "`#[inspect(rename = \"...\")]` has no effect on unnamed fields; \
             it applies to named struct fields and enum variants",
        ));
    }
    Ok(out)
}

/// Parse `#[inspect(...)]` on an enum variant: only `rename = "..."` is
/// supported on variants (`redact` and `skip` apply to fields).
fn parse_inspect_variant_attrs(attrs: &[syn::Attribute]) -> syn::Result<InspectFieldAttrs> {
    let out = parse_inspect_field_attrs(attrs)?;
    if out.redact || out.skip {
        let attr = attrs
            .iter()
            .find(|a| a.path().is_ident("inspect"))
            .expect("`redact` or `skip` implies an `#[inspect(...)]` attribute");
        return Err(syn::Error::new_spanned(
            attr,
            "`#[inspect(redact)]` and `#[inspect(skip)]` apply to fields, not enum variants; \
             enum variants only support `#[inspect(rename = \"...\")]`",
        ));
    }
    Ok(out)
}

pub(crate) fn expand_inspect(
    input: DeriveInput,
    target: ExpansionTarget,
) -> syn::Result<TokenStream2> {
    if matches!(input.data, Data::Union(_)) {
        return Err(syn::Error::new(
            input.span(),
            "`Inspect` cannot be derived for unions",
        ));
    }

    // `inspect` is a helper attribute for fields and enum variants only; the
    // derive defines no container-level options, so reject any such settings
    // instead of silently ignoring them.
    for attr in &input.attrs {
        if attr.path().is_ident("inspect") {
            return Err(syn::Error::new_spanned(
                attr,
                "`#[inspect(...)]` has no container-level options; place `redact` or `skip` \
                 on fields, or `rename = \"...\"` on named fields and enum variants",
            ));
        }
    }

    let ident = &input.ident;
    let nif_path = sdk_component_path(SdkComponent::Nif, target);

    // Collect non-skipped, non-redacted fields to bound generic parameters cleanly.
    let mut filtered_input = input.clone();
    filter_uninspected_fields(&mut filtered_input.data)?;
    let mut generics = input.generics.clone();
    bound_codec_fields(
        &mut generics,
        &filtered_input.data,
        ident,
        &quote!(dreamvm_nif::__private::Inspect),
        false,
    )?;
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    let body = match &input.data {
        Data::Struct(data) => inspect_struct_body(ident, &data.fields)?,
        Data::Enum(data) => inspect_enum_body(data)?,
        Data::Union(_) => unreachable!("unions rejected above"),
    };

    Ok(quote! {
        const _: () = {
            #[allow(unused_imports)]
            use #nif_path as dreamvm_nif;

            impl #impl_generics dreamvm_nif::__private::Inspect for #ident #ty_generics #where_clause {
                fn render_inspect<__S: dreamvm_nif::__private::TermSink>(
                    &self,
                    __sink: &mut __S,
                ) -> ::core::result::Result<
                    dreamvm_nif::__private::RawWord,
                    dreamvm_nif::__private::CoreEncodeError,
                > {
                    #body
                }
            }
        };
    })
}

fn filter_uninspected_fields(data: &mut Data) -> syn::Result<()> {
    match data {
        Data::Struct(s) => filter_fields(&mut s.fields)?,
        Data::Enum(e) => {
            for v in &mut e.variants {
                filter_fields(&mut v.fields)?;
            }
        }
        Data::Union(_) => {}
    }
    Ok(())
}

fn filter_fields(fields: &mut Fields) -> syn::Result<()> {
    match fields {
        Fields::Named(named) => {
            let mut kept = syn::punctuated::Punctuated::new();
            for f in named.named.iter() {
                let attrs = parse_inspect_field_attrs(&f.attrs)?;
                if !attrs.skip && !attrs.redact {
                    kept.push(f.clone());
                }
            }
            named.named = kept;
        }
        Fields::Unnamed(unnamed) => {
            let mut kept = syn::punctuated::Punctuated::new();
            for f in unnamed.unnamed.iter() {
                let attrs = parse_inspect_field_attrs(&f.attrs)?;
                if !attrs.skip && !attrs.redact {
                    kept.push(f.clone());
                }
            }
            unnamed.unnamed = kept;
        }
        Fields::Unit => {}
    }
    Ok(())
}

fn inspect_struct_body(ident: &Ident, fields: &Fields) -> syn::Result<TokenStream2> {
    match fields {
        Fields::Unit => {
            let tag = checked_wire_name(ident)?;
            Ok(quote! {
                static __TAG: dreamvm_nif::__private::CachedAtomKey =
                    dreamvm_nif::__private::CachedAtomKey::new(#tag);
                __sink.intern_cached_atom(&__TAG)
            })
        }
        Fields::Unnamed(unnamed) => {
            let tag = checked_wire_name(ident)?;
            let mut elems = Vec::new();
            for (index, field) in unnamed.unnamed.iter().enumerate() {
                let attrs = parse_inspect_unnamed_field_attrs(&field.attrs)?;
                if attrs.skip {
                    continue;
                }
                if attrs.redact {
                    elems.push(quote! {{
                        static __REDACTED: dreamvm_nif::__private::CachedAtomKey =
                            dreamvm_nif::__private::CachedAtomKey::new("$redacted");
                        __sink.intern_cached_atom(&__REDACTED)?
                    }});
                } else {
                    let idx = syn::Index::from(index);
                    elems.push(quote!(
                        dreamvm_nif::__private::Inspect::render_inspect(&self.#idx, __sink)?
                    ));
                }
            }
            Ok(quote! {
                static __TAG: dreamvm_nif::__private::CachedAtomKey =
                    dreamvm_nif::__private::CachedAtomKey::new(#tag);
                let __tag = __sink.intern_cached_atom(&__TAG)?;
                let __elems = [__tag, #(#elems),*];
                __sink.write_tuple(&__elems)
            })
        }
        Fields::Named(named) => {
            let mut seen = std::collections::HashSet::new();
            let mut entries = Vec::with_capacity(named.named.len());
            for field in &named.named {
                let id = field.ident.as_ref().expect("named field");
                let attrs = parse_inspect_field_attrs(&field.attrs)?;
                if attrs.skip {
                    continue;
                }
                let key = match attrs.rename {
                    Some(k) => k,
                    None => checked_wire_name(id)?,
                };
                if !seen.insert(key.clone()) {
                    return Err(syn::Error::new_spanned(
                        field,
                        format!("duplicate inspected map key `{key}`"),
                    ));
                }
                entries.push((key, attrs.redact, quote!(&self.#id)));
            }
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            let cap = entries.len();
            let pushes = entries.into_iter().map(|(key, redact, expr)| {
                if redact {
                    quote! {
                        {
                            let _ = #expr;
                            static __KEY: dreamvm_nif::__private::CachedAtomKey =
                                dreamvm_nif::__private::CachedAtomKey::new(#key);
                            static __REDACTED: dreamvm_nif::__private::CachedAtomKey =
                                dreamvm_nif::__private::CachedAtomKey::new("$redacted");
                            let __k = __sink.intern_cached_atom(&__KEY)?;
                            let __v = __sink.intern_cached_atom(&__REDACTED)?;
                            __pairs.push((__k, __v));
                        }
                    }
                } else {
                    quote! {
                        {
                            static __KEY: dreamvm_nif::__private::CachedAtomKey =
                                dreamvm_nif::__private::CachedAtomKey::new(#key);
                            let __k = __sink.intern_cached_atom(&__KEY)?;
                            let __v = dreamvm_nif::__private::Inspect::render_inspect(#expr, __sink)?;
                            __pairs.push((__k, __v));
                        }
                    }
                }
            });
            Ok(quote! {
                let mut __pairs = ::std::vec::Vec::with_capacity(#cap);
                #(#pushes)*
                __sink.write_map_pairs(&__pairs)
            })
        }
    }
}

fn inspect_enum_body(data: &syn::DataEnum) -> syn::Result<TokenStream2> {
    if data.variants.is_empty() {
        return Ok(quote!(match *self {}));
    }
    let mut arms = Vec::with_capacity(data.variants.len());
    for variant in &data.variants {
        let v_ident = &variant.ident;
        let v_attrs = parse_inspect_variant_attrs(&variant.attrs)?;
        let tag = match v_attrs.rename {
            Some(k) => k,
            None => checked_wire_name(v_ident)?,
        };
        match &variant.fields {
            Fields::Unit => {
                arms.push(quote! {
                    Self::#v_ident => {
                        static __TAG: dreamvm_nif::__private::CachedAtomKey =
                            dreamvm_nif::__private::CachedAtomKey::new(#tag);
                        __sink.intern_cached_atom(&__TAG)
                    }
                });
            }
            Fields::Unnamed(unnamed) => {
                let bindings: Vec<Ident> = (0..unnamed.unnamed.len())
                    .map(|i| format_ident!("__field_{i}"))
                    .collect();
                let mut elems = Vec::new();
                for (field, var) in unnamed.unnamed.iter().zip(&bindings) {
                    let attrs = parse_inspect_unnamed_field_attrs(&field.attrs)?;
                    if attrs.skip {
                        elems.push(quote! { let _ = #var; });
                        continue;
                    }
                    if attrs.redact {
                        elems.push(quote! {{
                            let _ = #var;
                            static __REDACTED: dreamvm_nif::__private::CachedAtomKey =
                                dreamvm_nif::__private::CachedAtomKey::new("$redacted");
                            __vals.push(__sink.intern_cached_atom(&__REDACTED)?);
                        }});
                    } else {
                        elems.push(quote! {
                            __vals.push(dreamvm_nif::__private::Inspect::render_inspect(#var, __sink)?);
                        });
                    }
                }
                let cap = unnamed.unnamed.len() + 1;
                arms.push(quote! {
                    Self::#v_ident(#(#bindings),*) => {
                        static __TAG: dreamvm_nif::__private::CachedAtomKey =
                            dreamvm_nif::__private::CachedAtomKey::new(#tag);
                        let mut __vals = ::std::vec::Vec::with_capacity(#cap);
                        __vals.push(__sink.intern_cached_atom(&__TAG)?);
                        #(#elems)*
                        __sink.write_tuple(&__vals)
                    }
                });
            }
            Fields::Named(named) => {
                let mut pats = Vec::with_capacity(named.named.len());
                let mut vars = Vec::with_capacity(named.named.len());
                for (i, field) in named.named.iter().enumerate() {
                    let f_id = field.ident.as_ref().expect("named field");
                    let var = format_ident!("__field_{i}");
                    pats.push(quote!(#f_id: #var));
                    vars.push(var);
                }
                let mut entries = Vec::with_capacity(named.named.len());
                let mut skip_uses = Vec::new();
                for (field, var) in named.named.iter().zip(&vars) {
                    let f_id = field.ident.as_ref().expect("named field");
                    let attrs = parse_inspect_field_attrs(&field.attrs)?;
                    if attrs.skip {
                        skip_uses.push(quote!(let _ = #var;));
                        continue;
                    }
                    let key = match attrs.rename {
                        Some(k) => k,
                        None => checked_wire_name(f_id)?,
                    };
                    entries.push((key, attrs.redact, quote!(#var)));
                }
                entries.sort_by(|a, b| a.0.cmp(&b.0));
                let cap = entries.len();
                let pushes = entries.into_iter().map(|(key, redact, expr)| {
                    if redact {
                        quote! {
                            {
                                let _ = #expr;
                                static __KEY: dreamvm_nif::__private::CachedAtomKey =
                                    dreamvm_nif::__private::CachedAtomKey::new(#key);
                                static __REDACTED: dreamvm_nif::__private::CachedAtomKey =
                                    dreamvm_nif::__private::CachedAtomKey::new("$redacted");
                                let __k = __sink.intern_cached_atom(&__KEY)?;
                                let __v = __sink.intern_cached_atom(&__REDACTED)?;
                                __pairs.push((__k, __v));
                            }
                        }
                    } else {
                        quote! {
                            {
                                static __KEY: dreamvm_nif::__private::CachedAtomKey =
                                    dreamvm_nif::__private::CachedAtomKey::new(#key);
                                let __k = __sink.intern_cached_atom(&__KEY)?;
                                let __v = dreamvm_nif::__private::Inspect::render_inspect(#expr, __sink)?;
                                __pairs.push((__k, __v));
                            }
                        }
                    }
                });
                arms.push(quote! {
                    Self::#v_ident { #(#pats),* } => {
                        #(#skip_uses)*
                        static __TAG: dreamvm_nif::__private::CachedAtomKey =
                            dreamvm_nif::__private::CachedAtomKey::new(#tag);
                        let __tag = __sink.intern_cached_atom(&__TAG)?;
                        let mut __pairs = ::std::vec::Vec::with_capacity(#cap);
                        #(#pushes)*
                        let __map = __sink.write_map_pairs(&__pairs)?;
                        __sink.write_tuple(&[__tag, __map])
                    }
                });
            }
        }
    }
    Ok(quote!(match self { #(#arms),* }))
}
