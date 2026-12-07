use std::collections::BTreeMap;

use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::{Fields, FieldsNamed, FieldsUnnamed, Ident, Variant, spanned::Spanned};

use crate::context::Context;

pub(crate) fn transcoder_decorator(
    ast: &syn::DeriveInput,
    root: &TokenStream,
) -> syn::Result<TokenStream> {
    let ctx = Context::from_ast(ast, root)?;
    let Some(variants) = ctx.variants.as_deref() else {
        return Err(syn::Error::new_spanned(
            ast,
            "NifTaggedEnum can only be derived for an enum",
        ));
    };

    // Rustler deduplicates atom declarations shared by variants and named
    // fields. A BTreeMap retains that behavior without HashMap iteration
    // nondeterminism in the expansion.
    let mut atom_defs = BTreeMap::new();
    let mut unit_atoms = BTreeMap::new();
    for variant in variants {
        let variant_atom_name = Context::ident_to_atom_name(&variant.ident);
        if matches!(variant.fields, Fields::Unit)
            && let Some(previous) = unit_atoms.insert(variant_atom_name.clone(), &variant.ident)
        {
            return Err(syn::Error::new_spanned(
                variant,
                format!(
                    "NifTaggedEnum unit variant `{}` encodes to the same atom `:{variant_atom_name}` as `{previous}`",
                    variant.ident
                ),
            ));
        }

        let mut variant_field_atoms = BTreeMap::new();
        for field in variant.fields.iter() {
            if let Some(ident) = &field.ident {
                let field_atom_name = Context::ident_to_atom_name(ident);
                if let Some(previous) = variant_field_atoms.insert(field_atom_name.clone(), ident) {
                    return Err(syn::Error::new_spanned(
                        field,
                        format!(
                            "NifTaggedEnum variant `{}` field `{ident}` encodes to the same map key `:{field_atom_name}` as `{previous}`",
                            variant.ident
                        ),
                    ));
                }
                atom_defs.insert(field_atom_name, Context::ident_to_atom_fun(ident));
            }
        }
        atom_defs.insert(
            variant_atom_name,
            Context::ident_to_atom_fun(&variant.ident),
        );
    }
    let atoms: Vec<_> = atom_defs
        .into_iter()
        .map(|(atom_name, atom_fun)| {
            quote! {
                #atom_fun = #atom_name,
            }
        })
        .collect();

    let atoms_module_name = ctx.atoms_module_name(Span::call_site());
    let atoms_module =
        crate::encode_decode_templates::atoms_module_decl(&ctx.root, &atoms_module_name, &atoms);
    let decoder = if ctx.decode() {
        gen_decoder(&ctx, variants, &atoms_module_name, atoms_module.clone())?
    } else {
        TokenStream::new()
    };
    let encoder = if ctx.encode() {
        gen_encoder(&ctx, variants, &atoms_module_name, atoms_module)?
    } else {
        TokenStream::new()
    };

    Ok(quote! {
        const _: () = {
            #decoder
            #encoder
        };
    })
}

fn gen_decoder(
    ctx: &Context<'_>,
    variants: &[&Variant],
    atoms_module_name: &Ident,
    atoms_module: TokenStream,
) -> syn::Result<TokenStream> {
    let root = &ctx.root;
    let enum_name = ctx.ident;
    let unit_decoders = variants
        .iter()
        .filter(|variant| matches!(variant.fields, Fields::Unit))
        .map(|variant| {
            let variant_ident = &variant.ident;
            let atom_fun = Context::ident_to_atom_fun(variant_ident);
            quote_spanned! { variant.span() =>
                if unit == #atoms_module_name::#atom_fun() {
                    return Ok(#enum_name::#variant_ident);
                }
            }
        });

    let mut payload_decoders = Vec::new();
    for variant in variants {
        let variant_ident = &variant.ident;
        let atom_fun = Context::ident_to_atom_fun(variant_ident);
        match &variant.fields {
            Fields::Unit => {}
            Fields::Unnamed(fields) => payload_decoders.push(gen_unnamed_decoder(
                ctx,
                fields,
                variant_ident,
                atoms_module_name,
                atom_fun,
            )),
            Fields::Named(fields) => payload_decoders.push(gen_named_decoder(
                ctx,
                fields,
                variant_ident,
                atoms_module_name,
                atom_fun,
            )?),
        }
    }

    Ok(crate::encode_decode_templates::decoder(
        ctx,
        atoms_module,
        quote! {
            if let Ok(unit) = #root::types::atom::Atom::from_term(term) {
                #(#unit_decoders)*
            } else if let Ok(tuple) = #root::types::tuple::get_tuple(term) {
                let name = tuple
                    .first()
                    .and_then(|&first| #root::types::atom::Atom::from_term(first).ok())
                    .ok_or(#root::Error::RaiseAtom("invalid_variant"))?;
                #(#payload_decoders)*
            }

            Err(#root::Error::RaiseAtom("invalid_variant"))
        },
    ))
}

fn gen_encoder(
    ctx: &Context<'_>,
    variants: &[&Variant],
    atoms_module_name: &Ident,
    atoms_module: TokenStream,
) -> syn::Result<TokenStream> {
    let root = &ctx.root;
    let enum_name = ctx.ident;
    let mut variant_encoders = Vec::with_capacity(variants.len());
    let mut pattern_bindings = Vec::new();
    for variant in variants {
        let variant_ident = &variant.ident;
        let atom_fun = Context::ident_to_atom_fun(variant_ident);
        variant_encoders.push(match &variant.fields {
            Fields::Unit => quote_spanned! { variant.span() =>
                #enum_name::#variant_ident => #root::Encoder::encode(&#atoms_module_name::#atom_fun(), env),
            },
            Fields::Unnamed(fields) => {
                gen_unnamed_encoder(
                    ctx,
                    fields,
                    variant_ident,
                    atoms_module_name,
                    atom_fun,
                    &mut pattern_bindings,
                )
            }
            Fields::Named(fields) => {
                gen_named_encoder(
                    ctx,
                    fields,
                    variant_ident,
                    atoms_module_name,
                    atom_fun,
                    &mut pattern_bindings,
                )?
            }
        });
    }

    // A caller `const` (or static, or unit struct) whose name matches a
    // generated binding would turn that match pattern into a constant pattern
    // (E0004). Same-named local `fn` items shadow caller items in the value
    // namespace while never resolving as a pattern constant, so every binding
    // below stays a fresh variable. Distinct variants may reuse a generated
    // name (fine for patterns, not for one block's items), so keep one shadow
    // item per name.
    pattern_bindings.sort_by_key(|binding| binding.to_string());
    pattern_bindings.dedup_by_key(|binding| binding.to_string());
    let shadow_items = pattern_bindings.iter().map(|binding| {
        quote! {
            #[allow(dead_code, non_snake_case)]
            fn #binding() {}
        }
    });

    Ok(crate::encode_decode_templates::encoder(
        ctx,
        atoms_module,
        quote! {
            #(#shadow_items)*
            match self {
                #(#variant_encoders)*
            }
        },
    ))
}

fn gen_unnamed_decoder(
    ctx: &Context<'_>,
    fields: &FieldsUnnamed,
    variant_ident: &Ident,
    atoms_module_name: &Ident,
    atom_fun: Ident,
) -> TokenStream {
    let root = &ctx.root;
    let enum_name = ctx.ident;
    let decoded_fields = fields.unnamed.iter().enumerate().map(|(index, field)| {
        let tuple_index = index + 1;
        // The variant constructor below supplies the field type, so the body
        // never re-splices it: a type macro expanding into a caller module
        // named like the atom helper must resolve outside this scope.
        quote_spanned! { field.span() =>
            #root::Decoder::decode(tuple[#tuple_index]).map_err(|_| {
                #root::Error::RaiseTerm(Box::new(format!(
                    "Could not decode field on position {}",
                    #tuple_index
                )))
            })?
        }
    });
    let payload_len = fields.unnamed.len();

    quote! {
        if name == #atoms_module_name::#atom_fun() {
            if tuple.len() - 1 != #payload_len {
                return Err(#root::Error::RaiseTerm(Box::new(format!(
                    "The tuple must have {} elements, but it has {}",
                    #payload_len + 1,
                    tuple.len()
                ))));
            }
            return Ok(#enum_name::#variant_ident(#(#decoded_fields),*));
        }
    }
}

fn gen_named_decoder(
    ctx: &Context<'_>,
    fields: &FieldsNamed,
    variant_ident: &Ident,
    atoms_module_name: &Ident,
    atom_fun: Ident,
) -> syn::Result<TokenStream> {
    let root = &ctx.root;
    let enum_name = ctx.ident;
    let enum_name_string = enum_name.to_string();
    let mut field_defs = Vec::with_capacity(fields.named.len());
    for field in fields.named.iter() {
        let ident = field.ident.as_ref().ok_or_else(|| {
            syn::Error::new_spanned(field, "tagged enum named fields require identifiers")
        })?;
        let field_atom = Context::ident_to_atom_fun(ident);
        let field_name = ident.to_string();
        // The decoded expression is inlined into the struct literal so the
        // expansion binds no locals: a caller `const` named like a would-be
        // binding would turn its `let` into a refutable constant pattern.
        // A missing key and an undecodable value raise the same field error.
        field_defs.push(quote_spanned! { field.span() =>
            #ident: tuple[1]
                .map_get(#atoms_module_name::#field_atom())
                .and_then(#root::Decoder::decode)
                .map_err(|_| {
                #root::Error::RaiseTerm(Box::new(format!(
                    "Could not decode field '{}' on Enum '{}'",
                    #field_name,
                    #enum_name_string
                )))
            })?
        });
    }

    Ok(quote! {
        if tuple.len() == 2 && name == #atoms_module_name::#atom_fun() {
            let _map_size = tuple[1].map_size().map_err(|_| {
                #root::Error::RaiseTerm(Box::new(
                    "The second element of the tuple must be a map"
                ))
            })?;
            return Ok(#enum_name::#variant_ident { #(#field_defs),* });
        }
    })
}

fn gen_unnamed_encoder(
    ctx: &Context<'_>,
    fields: &FieldsUnnamed,
    variant_ident: &Ident,
    atoms_module_name: &Ident,
    atom_fun: Ident,
    pattern_bindings: &mut Vec<Ident>,
) -> TokenStream {
    let root = &ctx.root;
    let enum_name = ctx.ident;
    let inners = (0..fields.unnamed.len())
        .map(|index| {
            let binding = ctx.fresh_ident(
                &format!("__dreamvm_rustler_inner_{index}"),
                Span::mixed_site(),
            );
            pattern_bindings.push(binding.clone());
            binding
        })
        .collect::<Vec<_>>();
    quote! {
        #enum_name::#variant_ident(#(#inners),*) => {
            #root::Encoder::encode(&(#atoms_module_name::#atom_fun(), #(#inners),*), env)
        }
    }
}

fn gen_named_encoder(
    ctx: &Context<'_>,
    fields: &FieldsNamed,
    variant_ident: &Ident,
    atoms_module_name: &Ident,
    atom_fun: Ident,
    pattern_bindings: &mut Vec<Ident>,
) -> syn::Result<TokenStream> {
    let root = &ctx.root;
    let enum_name = ctx.ident;
    let mut field_patterns = Vec::with_capacity(fields.named.len());
    let mut bindings = Vec::with_capacity(fields.named.len());
    let mut keys = Vec::with_capacity(fields.named.len());
    for (index, field) in fields.named.iter().enumerate() {
        let ident = field.ident.as_ref().ok_or_else(|| {
            syn::Error::new_spanned(field, "tagged enum named fields require identifiers")
        })?;
        let binding = ctx.fresh_ident(
            &format!("__dreamvm_rustler_field_{index}"),
            Span::mixed_site(),
        );
        pattern_bindings.push(binding.clone());
        let key = Context::ident_to_atom_fun(ident);
        field_patterns.push(quote! { #ident: #binding });
        bindings.push(binding);
        keys.push(key);
    }

    Ok(quote! {
        #enum_name::#variant_ident { #(#field_patterns),* } => {
            #root::types::tuple::make_tuple(
                env,
                &[
                    #root::Encoder::encode(&#atoms_module_name::#atom_fun(), env),
                    #root::Term::map_from_term_arrays(
                        env,
                        &[#(#root::Encoder::encode(&#atoms_module_name::#keys(), env)),*],
                        &[#(#root::Encoder::encode(&#bindings, env)),*],
                    )
                    .expect("Failed to create map"),
                ],
            )
        }
    })
}
