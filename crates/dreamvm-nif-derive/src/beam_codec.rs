#![forbid(unsafe_code)]

//! Zero-AST `#[derive(BeamEncode, BeamDecode)]` expansion targeting
//! `dreamvm_nif::core_codec` (`TermSink`, `TurnDecoder`, `CachedAtomKey`, and
//! `FlatMapFieldCache`).

use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::{Data, DeriveInput, Fields, Ident, Lifetime, LifetimeParam, spanned::Spanned};

use crate::{
    ExpansionTarget, MapKeyKind, SdkComponent, TermAttrs, bound_codec_fields, check_atom_length,
    checked_wire_name, inferred_wire_name, is_tuple_shaped, option_inner, parse_term_attrs,
    sdk_component_path, validate_term_attribute_locations, validate_unique_map_fields,
    validate_unique_variant_tags, wire_name_for_key,
};

pub(crate) fn expand_beam_encode(
    input: DeriveInput,
    target: ExpansionTarget,
) -> syn::Result<TokenStream2> {
    validate_term_attribute_locations(&input)?;
    if matches!(input.data, Data::Union(_)) {
        return Err(syn::Error::new(
            input.span(),
            "BeamEncode cannot be derived for unions",
        ));
    }

    let ident = &input.ident;
    let container = parse_term_attrs(&input.attrs)?;
    let nif_path = sdk_component_path(SdkComponent::Nif, target);

    let mut generics = input.generics.clone();
    bound_codec_fields(
        &mut generics,
        &input.data,
        ident,
        &quote!(dreamvm_nif::__private::BeamEncode),
        false,
    )?;
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();

    let body = match &input.data {
        Data::Struct(data) => beam_encode_struct_body(&container, ident, &data.fields)?,
        Data::Enum(data) => beam_encode_enum_body(&container, data)?,
        Data::Union(_) => unreachable!("unions rejected above"),
    };

    Ok(quote! {
        const _: () = {
            #[allow(unused_imports)]
            use #nif_path as dreamvm_nif;

            impl #impl_generics dreamvm_nif::__private::BeamEncode for #ident #ty_generics #where_clause {
                fn encode_beam<__S: dreamvm_nif::__private::TermSink>(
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

fn beam_encode_struct_body(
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
                Some(id) => quote!(&self.#id),
                None => {
                    let idx = syn::Index::from(index);
                    quote!(&self.#idx)
                }
            };
            quote!(dreamvm_nif::__private::BeamEncode::encode_beam(#access, __sink)?)
        });
        Ok(quote! {
            static __TAG: dreamvm_nif::__private::CachedAtomKey =
                dreamvm_nif::__private::CachedAtomKey::new(#tag);
            let __tag = __sink.intern_cached_atom(&__TAG)?;
            let __elems = [__tag, #(#values),*];
            __sink.write_tuple(&__elems)
        })
    } else {
        let binary_keys = container.keys == Some(MapKeyKind::Binary);
        let Fields::Named(named) = fields else {
            unreachable!("map-shaped structs have named fields")
        };
        validate_unique_map_fields(&named.named, binary_keys)?;
        let mut entries = Vec::with_capacity(named.named.len());
        for field in &named.named {
            let id = field.ident.as_ref().expect("named field");
            let attrs = parse_term_attrs(&field.attrs)?;
            let key = wire_name_for_key(&attrs, id, binary_keys)?;
            let value = quote!(&self.#id);
            let omit_none = container.elixir_struct.is_none() && option_inner(&field.ty).is_some();
            let value = if omit_none {
                quote!(dreamvm_nif::__private::BeamEncode::encode_beam(
                    __val, __sink
                )?)
            } else {
                quote!(dreamvm_nif::__private::BeamEncode::encode_beam(#value, __sink)?)
            };
            entries.push((key, value, omit_none.then(|| quote!(&self.#id))));
        }
        if let Some(module) = &container.elixir_struct {
            entries.push((
                "__struct__".to_owned(),
                quote!({
                    static __MODULE: dreamvm_nif::__private::CachedAtomKey =
                        dreamvm_nif::__private::CachedAtomKey::new(#module);
                    __sink.intern_cached_atom(&__MODULE)?
                }),
                None,
            ));
        }
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        Ok(beam_encode_map_block(entries, None, binary_keys))
    }
}

fn beam_encode_map_block(
    entries: Vec<(String, TokenStream2, Option<TokenStream2>)>,
    wrap_tagged_tuple: Option<TokenStream2>,
    binary_keys: bool,
) -> TokenStream2 {
    let cap = entries.len();
    let finish = |slice_expr: TokenStream2| match wrap_tagged_tuple {
        Some(tag_expr) => quote! {
            let __map = __sink.write_map_pairs(#slice_expr)?;
            __sink.write_tuple(&[#tag_expr, __map])
        },
        None => quote!(__sink.write_map_pairs(#slice_expr)),
    };
    if cap == 0 {
        return finish(quote!(&[]));
    }
    let stack = cap <= 32;
    let slots = entries.into_iter().map(|(key, value, optional)| {
        let key = beam_encode_key_expr(&key, binary_keys);
        let write = if stack {
            quote! { __pairs[__len] = (__k, __v); __len += 1; }
        } else {
            quote! { __pairs.push((__k, __v)); }
        };
        let entry = quote! {
            let __k = #key;
            let __v = #value;
            #write
        };
        match optional {
            Some(source) => quote! {
                if let ::core::option::Option::Some(__val) = #source { #entry }
            },
            None => quote! { { #entry } },
        }
    });
    let (storage, end) = if stack {
        (
            quote! {
                let mut __pairs = [(
                    dreamvm_nif::__private::RawWord::NIL,
                    dreamvm_nif::__private::RawWord::NIL,
                ); #cap];
                let mut __len = 0usize;
            },
            finish(quote!(&__pairs[..__len])),
        )
    } else {
        (
            quote!(let mut __pairs = ::std::vec::Vec::with_capacity(#cap);),
            finish(quote!(&__pairs)),
        )
    };
    quote! {
        #storage
        #(#slots)*
        #end
    }
}

fn beam_encode_key_expr(key: &str, binary_keys: bool) -> TokenStream2 {
    if binary_keys {
        let key_bytes = key.as_bytes();
        quote!(__sink.write_binary(&[#(#key_bytes),*])?)
    } else {
        quote! {{
            static __KEY: dreamvm_nif::__private::CachedAtomKey =
                dreamvm_nif::__private::CachedAtomKey::new(#key);
            __sink.intern_cached_atom(&__KEY)?
        }}
    }
}

fn beam_encode_enum_body(container: &TermAttrs, data: &syn::DataEnum) -> syn::Result<TokenStream2> {
    validate_unique_variant_tags(&data.variants)?;
    if data.variants.is_empty() {
        return Ok(quote!(match *self {}));
    }
    let container_binary_keys = container.keys == Some(MapKeyKind::Binary);
    let mut arms = Vec::with_capacity(data.variants.len());
    for variant in &data.variants {
        let v_ident = &variant.ident;
        let attrs = parse_term_attrs(&variant.attrs)?;
        let tag = match &attrs.rename {
            Some(lit) => {
                let name = lit.value();
                check_atom_length(&name, lit)?;
                name
            }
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
                let vals = bindings
                    .iter()
                    .map(|b| quote!(dreamvm_nif::__private::BeamEncode::encode_beam(#b, __sink)?));
                arms.push(quote! {
                    Self::#v_ident(#(#bindings),*) => {
                        static __TAG: dreamvm_nif::__private::CachedAtomKey =
                            dreamvm_nif::__private::CachedAtomKey::new(#tag);
                        let __tag = __sink.intern_cached_atom(&__TAG)?;
                        let __elems = [__tag, #(#vals),*];
                        __sink.write_tuple(&__elems)
                    }
                });
            }
            Fields::Named(named) => {
                let variant_binary_keys = attrs
                    .keys
                    .map(|k| k == MapKeyKind::Binary)
                    .unwrap_or(container_binary_keys);
                if !attrs.tuple {
                    validate_unique_map_fields(&named.named, variant_binary_keys)?;
                }
                // Bind fields by declaration index rather than raw source field names
                // so user field names never shadow generated locals (__sink, __tag, etc.).
                let mut pats = Vec::with_capacity(named.named.len());
                let mut vars = Vec::with_capacity(named.named.len());
                for (i, field) in named.named.iter().enumerate() {
                    let f_id = field.ident.as_ref().expect("named field");
                    let var = format_ident!("__field_{i}");
                    pats.push(quote!(#f_id: #var));
                    vars.push(var);
                }
                if attrs.tuple {
                    let vals = vars.iter().map(
                        |b| quote!(dreamvm_nif::__private::BeamEncode::encode_beam(#b, __sink)?),
                    );
                    arms.push(quote! {
                        Self::#v_ident { #(#pats),* } => {
                            static __TAG: dreamvm_nif::__private::CachedAtomKey =
                                dreamvm_nif::__private::CachedAtomKey::new(#tag);
                            let __tag = __sink.intern_cached_atom(&__TAG)?;
                            let __elems = [__tag, #(#vals),*];
                            __sink.write_tuple(&__elems)
                        }
                    });
                } else {
                    let mut entries = Vec::with_capacity(named.named.len());
                    for (field, var) in named.named.iter().zip(&vars) {
                        let f_id = field.ident.as_ref().expect("named field");
                        let f_attrs = parse_term_attrs(&field.attrs)?;
                        let key = wire_name_for_key(&f_attrs, f_id, variant_binary_keys)?;
                        let (value, optional) = if option_inner(&field.ty).is_some() {
                            (quote!(__val), Some(quote!(#var)))
                        } else {
                            (quote!(#var), None)
                        };
                        entries.push((
                            key,
                            quote!(dreamvm_nif::__private::BeamEncode::encode_beam(#value, __sink)?),
                            optional,
                        ));
                    }
                    entries.sort_by(|a, b| a.0.cmp(&b.0));
                    let map_block =
                        beam_encode_map_block(entries, Some(quote!(__tag)), variant_binary_keys);
                    arms.push(quote! {
                        Self::#v_ident { #(#pats),* } => {
                            static __TAG: dreamvm_nif::__private::CachedAtomKey =
                                dreamvm_nif::__private::CachedAtomKey::new(#tag);
                            let __tag = __sink.intern_cached_atom(&__TAG)?;
                            #map_block
                        }
                    });
                }
            }
        }
    }
    Ok(quote!(match self { #(#arms),* }))
}

// ===========================================================================
// #[derive(BeamDecode)]
// ===========================================================================

pub(crate) fn expand_beam_decode(
    input: DeriveInput,
    target: ExpansionTarget,
) -> syn::Result<TokenStream2> {
    validate_term_attribute_locations(&input)?;
    if matches!(input.data, Data::Union(_)) {
        return Err(syn::Error::new(
            input.span(),
            "BeamDecode cannot be derived for unions",
        ));
    }

    let ident = &input.ident;
    let container = parse_term_attrs(&input.attrs)?;
    let nif_path = sdk_component_path(SdkComponent::Nif, target);
    let (_, ty_generics, _) = input.generics.split_for_impl();

    let dec_lt = Lifetime::new("'__beam_dec", Span::call_site());
    let orig_lifetimes: Vec<Lifetime> = input
        .generics
        .lifetimes()
        .map(|lt| lt.lifetime.clone())
        .collect();

    let mut generics = input.generics.clone();
    bound_codec_fields(
        &mut generics,
        &input.data,
        ident,
        &quote!(dreamvm_nif::__private::BeamDecode<'__beam_dec>),
        true,
    )?;
    generics.params.insert(
        0,
        syn::GenericParam::Lifetime(LifetimeParam::new(dec_lt.clone())),
    );
    if !orig_lifetimes.is_empty() {
        let where_clause = generics.make_where_clause();
        for lt in &orig_lifetimes {
            where_clause
                .predicates
                .push(syn::parse_quote!(#dec_lt: #lt));
            where_clause
                .predicates
                .push(syn::parse_quote!(#lt: #dec_lt));
        }
    }
    let (impl_generics, _, where_clause) = generics.split_for_impl();

    let body = match &input.data {
        Data::Struct(data) => beam_decode_struct_body(&container, ident, &data.fields, &dec_lt)?,
        Data::Enum(data) => beam_decode_enum_body(&container, data, &dec_lt)?,
        Data::Union(_) => unreachable!("unions rejected above"),
    };

    let policy = if orig_lifetimes.is_empty() {
        let mut policy_generics = input.generics.clone();
        policy_generics
            .make_where_clause()
            .predicates
            .push(syn::parse_quote!(
                Self: for<'__beam_dec> dreamvm_nif::__private::BeamDecode<'__beam_dec>
            ));
        let (policy_impl, _, policy_where) = policy_generics.split_for_impl();
        quote! {
            impl #policy_impl dreamvm_nif::imports::ImportResultPolicy
                for #ident #ty_generics #policy_where
            {
                type Value = Self;
                type Error = ::core::convert::Infallible;

                fn decode_reply(reply: dreamvm_nif::imports::ImportReply)
                    -> ::core::result::Result<Self, dreamvm_nif::ImportError>
                {
                    dreamvm_nif::imports::decode_import_reply(reply)
                }
            }
        }
    } else {
        quote!()
    };

    Ok(quote! {
        const _: () = {
            #[allow(unused_imports)]
            use #nif_path as dreamvm_nif;

            #policy

            impl #impl_generics dreamvm_nif::__private::BeamDecode<'__beam_dec>
                for #ident #ty_generics #where_clause
            {
                fn decode_beam<'__beam_turn>(
                    __dec: &dreamvm_nif::__private::TurnDecoder<'__beam_dec, '__beam_turn>,
                    __word: dreamvm_nif::__private::BrandWord<'__beam_turn>,
                ) -> ::core::result::Result<Self, dreamvm_nif::__private::CoreDecodeError> {
                    #body
                }
            }
        };
    })
}

/// Expression reading element `index_1based` of the tuple in `word`. The
/// header arity is checked separately from element extent, so a tuple whose
/// slot is unavailable decodes to a typed shape error.
fn tuple_element(word: &str, index_1based: usize) -> TokenStream2 {
    let word = format_ident!("{word}");
    quote! {
        __dec.read().tuple_element_1based(#word, #index_1based).ok_or(
            dreamvm_nif::__private::CoreDecodeError::WrongType {
                expected: "tuple element",
                actual: "truncated tuple",
            },
        )?
    }
}

fn beam_decode_struct_body(
    container: &TermAttrs,
    ident: &Ident,
    fields: &Fields,
    turn_lt: &Lifetime,
) -> syn::Result<TokenStream2> {
    if is_tuple_shaped(container, fields) {
        let tag = match &container.tag {
            Some(tag) => tag.clone(),
            None => checked_wire_name(ident)?,
        };
        let expected_arity = 1 + fields.len();
        let mut decodes = Vec::with_capacity(fields.len());
        let mut inits = Vec::with_capacity(fields.len());
        for (idx, field) in fields.iter().enumerate() {
            let var = format_ident!("__field_{idx}");
            let pos_1based = 2 + idx;
            let element = tuple_element("__word", pos_1based);
            let ty = &field.ty;
            let record_err = match &field.ident {
                Some(f_id) => {
                    let wire = inferred_wire_name(f_id);
                    quote!(__dec.record_field_err(#wire, __elem_w, __e))
                }
                None => quote!(__dec.record_index_err(#idx, __elem_w, __e)),
            };
            decodes.push(quote! {
                let #var = {
                    let __elem_w = #element;
                    <#ty as dreamvm_nif::__private::BeamDecode<#turn_lt>>::decode_beam(
                        __dec,
                        __elem_w,
                    )
                    .map_err(|__e| #record_err)?
                };
            });
            match &field.ident {
                Some(f_id) => inits.push(quote!(#f_id: #var)),
                None => inits.push(quote!(#var)),
            }
        }
        let construct = match fields {
            Fields::Named(_) => quote!(Self { #(#inits),* }),
            Fields::Unnamed(_) => quote!(Self(#(#inits),*)),
            Fields::Unit => quote!(Self),
        };
        let tag_element = tuple_element("__word", 1);
        Ok(quote! {
            if __dec.read().tuple_arity(__word) != ::core::option::Option::Some(#expected_arity) {
                return ::core::result::Result::Err(
                    dreamvm_nif::__private::CoreDecodeError::WrongType {
                        expected: "tagged tuple",
                        actual: "mismatched arity or non-tuple",
                    },
                );
            }
            static __TAG: dreamvm_nif::__private::CachedAtomKey =
                dreamvm_nif::__private::CachedAtomKey::new(#tag);
            let __tag_w = #tag_element;
            let ::core::option::Option::Some(__obs_atom) = __tag_w.as_atom() else {
                return ::core::result::Result::Err(
                    dreamvm_nif::__private::CoreDecodeError::WrongType {
                        expected: "atom tuple tag",
                        actual: "non-atom tuple tag",
                    },
                );
            };
            if __TAG.lookup_existing(__dec.atoms(), __dec.vm_atom_domain())
                != ::core::option::Option::Some(__obs_atom)
            {
                return ::core::result::Result::Err(
                    dreamvm_nif::__private::CoreDecodeError::WrongType {
                        expected: concat!("tuple tagged ", #tag),
                        actual: "different tuple tag",
                    },
                );
            }
            #(#decodes)*
            ::core::result::Result::Ok(#construct)
        })
    } else {
        let binary_keys = container.keys == Some(MapKeyKind::Binary);
        let Fields::Named(named) = fields else {
            unreachable!("map-shaped structs have named fields")
        };
        validate_unique_map_fields(&named.named, binary_keys)?;
        let tag_check = container.elixir_struct.as_ref().map(|module| {
            quote! {
                static __MODULE: dreamvm_nif::__private::CachedAtomKey =
                    dreamvm_nif::__private::CachedAtomKey::new(#module);
                static __STRUCT_IC: dreamvm_nif::__private::FlatMapFieldCache =
                    dreamvm_nif::__private::FlatMapFieldCache::new();
                __dec.ensure_elixir_struct(__word, &__MODULE, &__STRUCT_IC)?;
            }
        });
        let (stmts, field_inits) = beam_decode_named_map_fields(
            &named.named,
            "__word",
            turn_lt,
            binary_keys,
            container.elixir_struct.is_some(),
        )?;
        Ok(quote! {
            #tag_check
            #stmts
            ::core::result::Result::Ok(Self { #(#field_inits),* })
        })
    }
}

// Clean helper returning `(TokenStream2, Vec<TokenStream2>)` directly without marker tricks:
fn beam_decode_named_map_fields(
    named: &syn::punctuated::Punctuated<syn::Field, syn::Token![,]>,
    map_var_ident: &str,
    turn_lt: &Lifetime,
    binary_keys: bool,
    require_optional_keys: bool,
) -> syn::Result<(TokenStream2, Vec<TokenStream2>)> {
    let map_var = Ident::new(map_var_ident, Span::call_site());
    let mut stmts = Vec::with_capacity(named.len() + 1);
    let mut field_inits = Vec::with_capacity(named.len());

    if named.is_empty() {
        stmts.push(quote! {
            __dec.ensure_map(#map_var)?;
        });
    }

    for (idx, field) in named.iter().enumerate() {
        let f_id = field.ident.as_ref().expect("named field");
        let attrs = parse_term_attrs(&field.attrs)?;
        let wire_name = wire_name_for_key(&attrs, f_id, binary_keys)?;
        let var = format_ident!("__map_field_{idx}");
        let ty = &field.ty;

        let lookup = if binary_keys {
            let key_bytes = wire_name.as_bytes();
            quote!(__dec.get_binary_map_field(#map_var, &[#(#key_bytes),*])?)
        } else {
            let key_static = format_ident!("__KEY_{idx}");
            let ic_static = format_ident!("__IC_{idx}");
            stmts.push(quote! {
                static #key_static: dreamvm_nif::__private::CachedAtomKey =
                    dreamvm_nif::__private::CachedAtomKey::new(#wire_name);
                static #ic_static: dreamvm_nif::__private::FlatMapFieldCache =
                    dreamvm_nif::__private::FlatMapFieldCache::new();
            });
            quote!(__dec.get_cached_map_field(#map_var, &#key_static, &#ic_static)?)
        };

        let extract = if !require_optional_keys && option_inner(ty).is_some() {
            quote! {
                let #var: #ty = match #lookup {
                    ::core::option::Option::Some(__fw) => {
                        <#ty as dreamvm_nif::__private::BeamDecode<#turn_lt>>::decode_beam(__dec, __fw)
                            .map_err(|__e| __dec.record_field_err(#wire_name, __fw, __e))?
                    }
                    ::core::option::Option::None => ::core::option::Option::None,
                };
            }
        } else if attrs.default {
            quote! {
                let #var: #ty = match #lookup {
                    ::core::option::Option::Some(__fw) => {
                        <#ty as dreamvm_nif::__private::BeamDecode<#turn_lt>>::decode_beam(__dec, __fw)
                            .map_err(|__e| __dec.record_field_err(#wire_name, __fw, __e))?
                    }
                    ::core::option::Option::None => ::core::default::Default::default(),
                };
            }
        } else {
            quote! {
                let #var: #ty = match #lookup {
                    ::core::option::Option::Some(__fw) => {
                        <#ty as dreamvm_nif::__private::BeamDecode<#turn_lt>>::decode_beam(__dec, __fw)
                            .map_err(|__e| __dec.record_field_err(#wire_name, __fw, __e))?
                    }
                    ::core::option::Option::None => {
                        return ::core::result::Result::Err(
                            dreamvm_nif::__private::CoreDecodeError::MissingField {
                                field: #wire_name,
                            },
                        );
                    }
                };
            }
        };

        stmts.push(extract);
        field_inits.push(quote!(#f_id: #var));
    }

    Ok((quote!(#(#stmts)*), field_inits))
}

fn beam_decode_enum_body(
    container: &TermAttrs,
    data: &syn::DataEnum,
    turn_lt: &Lifetime,
) -> syn::Result<TokenStream2> {
    validate_unique_variant_tags(&data.variants)?;
    let container_binary_keys = container.keys == Some(MapKeyKind::Binary);
    let mut unit_checks = Vec::new();
    let mut tuple_checks = Vec::new();

    for (v_idx, variant) in data.variants.iter().enumerate() {
        let v_ident = &variant.ident;
        let attrs = parse_term_attrs(&variant.attrs)?;
        let tag = match &attrs.rename {
            Some(lit) => {
                let name = lit.value();
                check_atom_length(&name, lit)?;
                name
            }
            None => checked_wire_name(v_ident)?,
        };
        let tag_static = format_ident!("__VARIANT_TAG_{v_idx}");
        match &variant.fields {
            Fields::Unit => {
                unit_checks.push(quote! {
                    {
                        static #tag_static: dreamvm_nif::__private::CachedAtomKey =
                            dreamvm_nif::__private::CachedAtomKey::new(#tag);
                        if #tag_static.lookup_existing(__dec.atoms(), __dec.vm_atom_domain())
                            == ::core::option::Option::Some(__atom_id)
                        {
                            return ::core::result::Result::Ok(Self::#v_ident);
                        }
                    }
                });
            }
            Fields::Unnamed(unnamed) => {
                let expected_arity = 1 + unnamed.unnamed.len();
                let mut decodes = Vec::with_capacity(unnamed.unnamed.len());
                let mut vars = Vec::with_capacity(unnamed.unnamed.len());
                for (i, field) in unnamed.unnamed.iter().enumerate() {
                    let var = format_ident!("__v_field_{i}");
                    let pos_1based = 2 + i;
                    let element = tuple_element("__word", pos_1based);
                    let ty = &field.ty;
                    decodes.push(quote! {
                        let #var = {
                            let __elem_w = #element;
                            <#ty as dreamvm_nif::__private::BeamDecode<#turn_lt>>::decode_beam(
                                __dec,
                                __elem_w,
                            )
                            .map_err(|__e| __dec.record_index_err(#i, __elem_w, __e))?
                        };
                    });
                    vars.push(var);
                }
                tuple_checks.push(quote! {
                    {
                        static #tag_static: dreamvm_nif::__private::CachedAtomKey =
                            dreamvm_nif::__private::CachedAtomKey::new(#tag);
                        if #tag_static.lookup_existing(__dec.atoms(), __dec.vm_atom_domain())
                            == ::core::option::Option::Some(__tag_atom)
                        {
                            if __arity != #expected_arity {
                                return ::core::result::Result::Err(
                                    dreamvm_nif::__private::CoreDecodeError::WrongType {
                                        expected: "enum variant tuple arity",
                                        actual: "mismatched variant tuple arity",
                                    },
                                );
                            }
                            #(#decodes)*
                            return ::core::result::Result::Ok(Self::#v_ident(#(#vars),*));
                        }
                    }
                });
            }
            Fields::Named(named) => {
                let variant_binary_keys = attrs
                    .keys
                    .map(|k| k == MapKeyKind::Binary)
                    .unwrap_or(container_binary_keys);
                if !attrs.tuple {
                    validate_unique_map_fields(&named.named, variant_binary_keys)?;
                }
                if attrs.tuple {
                    let expected_arity = 1 + named.named.len();
                    let mut decodes = Vec::with_capacity(named.named.len());
                    let mut inits = Vec::with_capacity(named.named.len());
                    for (i, field) in named.named.iter().enumerate() {
                        let f_id = field.ident.as_ref().expect("named field");
                        let f_wire = inferred_wire_name(f_id);
                        let var = format_ident!("__v_field_{i}");
                        let pos_1based = 2 + i;
                        let element = tuple_element("__word", pos_1based);
                        let ty = &field.ty;
                        decodes.push(quote! {
                            let #var = {
                                let __elem_w = #element;
                                <#ty as dreamvm_nif::__private::BeamDecode<#turn_lt>>::decode_beam(
                                    __dec,
                                    __elem_w,
                                )
                                .map_err(|__e| __dec.record_field_err(#f_wire, __elem_w, __e))?
                            };
                        });
                        inits.push(quote!(#f_id: #var));
                    }
                    tuple_checks.push(quote! {
                        {
                            static #tag_static: dreamvm_nif::__private::CachedAtomKey =
                                dreamvm_nif::__private::CachedAtomKey::new(#tag);
                            if #tag_static.lookup_existing(__dec.atoms(), __dec.vm_atom_domain())
                                == ::core::option::Option::Some(__tag_atom)
                            {
                                if __arity != #expected_arity {
                                    return ::core::result::Result::Err(
                                        dreamvm_nif::__private::CoreDecodeError::WrongType {
                                            expected: "enum variant tuple arity",
                                            actual: "mismatched variant tuple arity",
                                        },
                                    );
                                }
                                #(#decodes)*
                                return ::core::result::Result::Ok(Self::#v_ident { #(#inits),* });
                            }
                        }
                    });
                } else {
                    let (stmts, inits) = beam_decode_named_map_fields(
                        &named.named,
                        "__payload_map",
                        turn_lt,
                        variant_binary_keys,
                        false,
                    )?;
                    let payload_element = tuple_element("__word", 2);
                    tuple_checks.push(quote! {
                        {
                            static #tag_static: dreamvm_nif::__private::CachedAtomKey =
                                dreamvm_nif::__private::CachedAtomKey::new(#tag);
                            if #tag_static.lookup_existing(__dec.atoms(), __dec.vm_atom_domain())
                                == ::core::option::Option::Some(__tag_atom)
                            {
                                if __arity != 2 {
                                    return ::core::result::Result::Err(
                                        dreamvm_nif::__private::CoreDecodeError::WrongType {
                                            expected: "2-tuple {tag, map}",
                                            actual: "mismatched variant tuple arity",
                                        },
                                    );
                                }
                                let __payload_map = #payload_element;
                                #stmts
                                return ::core::result::Result::Ok(Self::#v_ident { #(#inits),* });
                            }
                        }
                    });
                }
            }
        }
    }

    let tag_element = tuple_element("__word", 1);
    Ok(quote! {
        if let ::core::option::Option::Some(__atom_id) = __word.as_atom() {
            #(#unit_checks)*
            return ::core::result::Result::Err(
                dreamvm_nif::__private::CoreDecodeError::WrongType {
                    expected: "known enum unit variant atom",
                    actual: "unknown atom",
                },
            );
        }
        let ::core::option::Option::Some(__arity) = __dec.read().tuple_arity(__word) else {
            return ::core::result::Result::Err(
                dreamvm_nif::__private::CoreDecodeError::WrongType {
                    expected: "enum atom or tagged tuple",
                    actual: "non-atom non-tuple",
                },
            );
        };
        if __arity == 0 {
            return ::core::result::Result::Err(
                dreamvm_nif::__private::CoreDecodeError::WrongType {
                    expected: "non-empty tagged enum tuple",
                    actual: "empty tuple",
                },
            );
        }
        let __tag_w = #tag_element;
        let ::core::option::Option::Some(__tag_atom) = __tag_w.as_atom() else {
            return ::core::result::Result::Err(
                dreamvm_nif::__private::CoreDecodeError::WrongType {
                    expected: "atom variant tag",
                    actual: "non-atom tuple element 1",
                },
            );
        };
        #(#tuple_checks)*
        ::core::result::Result::Err(
            dreamvm_nif::__private::CoreDecodeError::WrongType {
                expected: "known enum tagged tuple variant",
                actual: "unknown variant tag",
            },
        )
    })
}
