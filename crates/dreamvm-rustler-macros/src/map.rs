use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::{Data, Field, Ident, spanned::Spanned};

use crate::context::Context;

pub(crate) fn transcoder_decorator(
    ast: &syn::DeriveInput,
    root: &TokenStream,
) -> syn::Result<TokenStream> {
    let ctx = Context::from_ast(ast, root)?;
    let (Data::Struct(data), Some(fields)) = (&ast.data, ctx.struct_fields.as_deref()) else {
        return Err(syn::Error::new_spanned(
            ast,
            "NifMap can only be derived for a struct",
        ));
    };
    if ctx.is_tuple_struct {
        return Err(syn::Error::new_spanned(
            &data.fields,
            "NifMap requires named fields or a unit struct",
        ));
    }

    let field_atoms = ctx.field_atoms()?;
    let atoms_module_name = ctx.atoms_module_name(Span::call_site());
    // Fieldless NifMap encoding accepts no field keys, so it declares no
    // helper module either.
    let atoms_module = if fields.is_empty() {
        TokenStream::new()
    } else {
        crate::encode_decode_templates::atoms_module_decl(
            &ctx.root,
            &atoms_module_name,
            &field_atoms,
        )
    };
    let decoder = if ctx.decode() {
        gen_decoder(&ctx, fields, &atoms_module_name, atoms_module.clone())?
    } else {
        TokenStream::new()
    };
    let encoder = if ctx.encode() {
        gen_encoder(&ctx, fields, &atoms_module_name, atoms_module)?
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
    fields: &[&Field],
    atoms_module_name: &Ident,
    atoms_module: TokenStream,
) -> syn::Result<TokenStream> {
    let root = &ctx.root;
    let struct_name = ctx.ident;
    if fields.is_empty() {
        // Fieldless NifMap decoding accepts any term and references no
        // atoms, so it declares no helper module.
        return Ok(crate::encode_decode_templates::decoder(
            ctx,
            TokenStream::new(),
            quote! {
                let _ = term;
                Ok(#struct_name {})
            },
        ));
    }

    let mut assignments = Vec::with_capacity(fields.len());
    let mut field_defs = Vec::with_capacity(fields.len());
    for (index, field) in fields.iter().enumerate() {
        let ident = field
            .ident
            .as_ref()
            .ok_or_else(|| syn::Error::new_spanned(field, "NifMap requires named struct fields"))?;
        let atom_fun = Context::field_atom_fun(index);
        let variable = Context::escape_ident_with_index(&ident.to_string(), index, "map");
        assignments.push(quote_spanned! { field.span() =>
            let #variable = try_decode_field(term, #atoms_module_name::#atom_fun())?;
        });
        field_defs.push(quote! { #ident: #variable });
    }

    Ok(crate::encode_decode_templates::decoder(
        ctx,
        atoms_module,
        quote! {
            fn try_decode_field<'a, T>(
                term: #root::Term<'a>,
                field: #root::Atom,
            ) -> #root::NifResult<T>
            where
                T: #root::Decoder<'a>,
            {
                match #root::Decoder::decode(term.map_get(&field)?) {
                    Err(_) => Err(#root::Error::RaiseTerm(Box::new(format!(
                        "Could not decode field :{:?} on %{{}}",
                        field
                    )))),
                    Ok(value) => Ok(value),
                }
            }

            #(#assignments)*
            Ok(#struct_name { #(#field_defs),* })
        },
    ))
}

fn gen_encoder(
    ctx: &Context<'_>,
    fields: &[&Field],
    atoms_module_name: &Ident,
    atoms_module: TokenStream,
) -> syn::Result<TokenStream> {
    let root = &ctx.root;
    let mut keys = Vec::with_capacity(fields.len());
    let mut values = Vec::with_capacity(fields.len());
    for (index, field) in fields.iter().enumerate() {
        let ident = field
            .ident
            .as_ref()
            .ok_or_else(|| syn::Error::new_spanned(field, "NifMap requires named struct fields"))?;
        let atom_fun = Context::field_atom_fun(index);
        keys.push(quote! { #root::Encoder::encode(&#atoms_module_name::#atom_fun(), env) });
        values.push(quote! { #root::Encoder::encode(&self.#ident, env) });
    }

    Ok(crate::encode_decode_templates::encoder(
        ctx,
        atoms_module,
        quote! {
            #root::Term::map_from_term_arrays(
                env,
                &[#(#keys),*],
                &[#(#values),*],
            )
            .unwrap()
        },
    ))
}
