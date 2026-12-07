use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::{Field, Ident, Index, spanned::Spanned};

use crate::RustlerAttr;
use crate::context::Context;

pub(crate) fn transcoder_decorator(
    ast: &syn::DeriveInput,
    root: &TokenStream,
) -> syn::Result<TokenStream> {
    let ctx = Context::from_ast(ast, root)?;
    let Some(fields) = ctx.struct_fields.as_deref() else {
        return Err(syn::Error::new_spanned(
            ast,
            "NifRecord can only be derived for a struct",
        ));
    };
    let record_tag = ctx
        .attrs
        .iter()
        .find_map(|attr| match attr {
            RustlerAttr::Tag(tag) => Some(tag),
            _ => None,
        })
        .ok_or_else(|| {
            syn::Error::new_spanned(ast, "NifRecord requires `#[tag = \"record_name\"]`")
        })?;
    let atoms_module_name = ctx.atoms_module_name(Span::call_site());
    let atom_defs = [quote! { atom_tag = #record_tag, }];
    let atoms_module = crate::encode_decode_templates::atoms_module_decl(
        &ctx.root,
        &atoms_module_name,
        &atom_defs,
    );
    let decoder = if ctx.decode() {
        gen_decoder(&ctx, fields, &atoms_module_name, atoms_module.clone())
    } else {
        TokenStream::new()
    };
    let encoder = if ctx.encode() {
        gen_encoder(&ctx, fields, &atoms_module_name, atoms_module)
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
) -> TokenStream {
    let root = &ctx.root;
    let struct_name = ctx.ident;
    let struct_name_string = struct_name.to_string();
    let mut assignments = Vec::with_capacity(fields.len());
    let mut field_defs = Vec::with_capacity(fields.len());

    for (index, field) in fields.iter().enumerate() {
        let ident = field.ident.as_ref();
        let position = ident.map_or_else(|| index.to_string(), ToString::to_string);
        let tuple_index = index + 1;
        let variable = Context::escape_ident(&position, "record");
        assignments.push(quote_spanned! { field.span() =>
            let #variable = try_decode_index(&terms, #position, #tuple_index)?;
        });
        field_defs.push(match ident {
            Some(ident) => quote! { #ident: #variable },
            None => quote! { #variable },
        });
    }

    let field_count = field_defs.len();
    let construct = if ctx.is_tuple_struct {
        quote! {
            #(#assignments)*
            Ok(#struct_name(#(#field_defs),*))
        }
    } else {
        quote! {
            #(#assignments)*
            Ok(#struct_name { #(#field_defs),* })
        }
    };

    crate::encode_decode_templates::decoder(
        ctx,
        atoms_module,
        quote! {
            let terms = match #root::types::tuple::get_tuple(term) {
                Err(_) => {
                    return Err(#root::Error::RaiseTerm(Box::new(format!(
                        "Invalid Record structure for {}",
                        #struct_name_string
                    ))));
                }
                Ok(value) => value,
            };
            if terms.len() != #field_count + 1 {
                return Err(#root::Error::RaiseAtom("invalid_record"));
            }

            let tag: #root::types::atom::Atom = terms[0].decode()?;
            if tag != #atoms_module_name::atom_tag() {
                return Err(#root::Error::RaiseAtom("invalid_record"));
            }

            fn try_decode_index<'a, T>(
                terms: &[#root::Term<'a>],
                position: &str,
                index: usize,
            ) -> #root::NifResult<T>
            where
                T: #root::Decoder<'a>,
            {
                match #root::Decoder::decode(terms[index]) {
                    Err(_) => Err(#root::Error::RaiseTerm(Box::new(format!(
                        "Could not decode field {} on Record {}",
                        position,
                        #struct_name_string
                    )))),
                    Ok(value) => Ok(value),
                }
            }

            #construct
        },
    )
}

fn gen_encoder(
    ctx: &Context<'_>,
    fields: &[&Field],
    atoms_module_name: &Ident,
    atoms_module: TokenStream,
) -> TokenStream {
    let root = &ctx.root;
    let field_encoders = fields.iter().enumerate().map(|(index, field)| {
        let index = Index::from(index);
        let source = match field.ident.as_ref() {
            Some(ident) => quote! { self.#ident },
            None => quote! { self.#index },
        };
        quote_spanned! { field.span() => #root::Encoder::encode(&#source, env) }
    });

    crate::encode_decode_templates::encoder(
        ctx,
        atoms_module,
        quote! {
            let fields = [
                #root::Encoder::encode(&#atoms_module_name::atom_tag(), env),
                #(#field_encoders),*
            ];
            #root::types::tuple::make_tuple(env, &fields)
        },
    )
}
