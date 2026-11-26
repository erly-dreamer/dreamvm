use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::{Data, Field, Index, spanned::Spanned};

use crate::context::Context;

pub(crate) fn transcoder_decorator(ast: &syn::DeriveInput) -> syn::Result<TokenStream> {
    let ctx = Context::from_ast(ast)?;
    let fields = match &ast.data {
        Data::Struct(_) => ctx.struct_fields.as_deref().unwrap_or_default(),
        _ => {
            return Err(syn::Error::new_spanned(
                ast,
                "NifTuple can only be derived for a struct",
            ));
        }
    };

    let decoder = if ctx.decode() {
        gen_decoder(&ctx, fields)
    } else {
        TokenStream::new()
    };
    let encoder = if ctx.encode() {
        gen_encoder(&ctx, fields)
    } else {
        TokenStream::new()
    };
    Ok(quote! {
        #decoder
        #encoder
    })
}

fn gen_decoder(ctx: &Context<'_>, fields: &[&Field]) -> TokenStream {
    let struct_name = ctx.ident;
    let struct_name_string = struct_name.to_string();
    let mut assignments = Vec::with_capacity(fields.len());
    let mut field_defs = Vec::with_capacity(fields.len());

    for (index, field) in fields.iter().enumerate() {
        let ident = field.ident.as_ref();
        let position = ident.map_or_else(|| index.to_string(), ToString::to_string);
        let variable = Context::escape_ident(&position, "struct");
        assignments.push(quote_spanned! { field.span() =>
            let #variable = try_decode_index(&terms, #position, #index)?;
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
        TokenStream::new(),
        quote! {
            let terms = ::rustler::types::tuple::get_tuple(term)?;
            if terms.len() != #field_count {
                return Err(::rustler::Error::BadArg);
            }

            fn try_decode_index<'a, T>(
                terms: &[::rustler::Term<'a>],
                position: &str,
                index: usize,
            ) -> ::rustler::NifResult<T>
            where
                T: ::rustler::Decoder<'a>,
            {
                match ::rustler::Decoder::decode(terms[index]) {
                    Err(_) => Err(::rustler::Error::RaiseTerm(Box::new(format!(
                        "Could not decode field {} on {}",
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

fn gen_encoder(ctx: &Context<'_>, fields: &[&Field]) -> TokenStream {
    let field_encoders = fields.iter().enumerate().map(|(index, field)| {
        let index = Index::from(index);
        let source = match field.ident.as_ref() {
            Some(ident) => quote! { self.#ident },
            None => quote! { self.#index },
        };
        quote_spanned! { field.span() => ::rustler::Encoder::encode(&#source, env) }
    });

    crate::encode_decode_templates::encoder(
        ctx,
        TokenStream::new(),
        quote! {
            use ::rustler::Encoder;
            let fields = [#(#field_encoders),*];
            ::rustler::types::tuple::make_tuple(env, &fields)
        },
    )
}
