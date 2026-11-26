use proc_macro2::TokenStream;
use quote::{quote, quote_spanned};
use syn::{Data, Fields, Variant, spanned::Spanned};

use crate::context::Context;

pub(crate) fn transcoder_decorator(ast: &syn::DeriveInput) -> syn::Result<TokenStream> {
    let ctx = Context::from_ast(ast)?;
    let variants = match &ast.data {
        Data::Enum(_) => ctx.variants.as_deref().unwrap_or_default(),
        _ => {
            return Err(syn::Error::new_spanned(
                ast,
                "NifUntaggedEnum can only be derived for an enum",
            ));
        }
    };

    for variant in variants {
        if !matches!(&variant.fields, Fields::Unnamed(fields) if fields.unnamed.len() == 1) {
            return Err(syn::Error::new_spanned(
                variant,
                "NifUntaggedEnum requires every variant to have exactly one unnamed field",
            ));
        }
    }

    let decoder = if ctx.decode() {
        gen_decoder(&ctx, variants)
    } else {
        TokenStream::new()
    };
    let encoder = if ctx.encode() {
        gen_encoder(&ctx, variants)
    } else {
        TokenStream::new()
    };

    Ok(quote! {
        #decoder
        #encoder
    })
}

fn gen_decoder(ctx: &Context<'_>, variants: &[&Variant]) -> TokenStream {
    let enum_name = ctx.ident;
    let variant_decoders = variants.iter().map(|variant| {
        let variant_name = &variant.ident;
        let field_type = &variant.fields.iter().next().expect("validated newtype").ty;
        quote_spanned! { variant.span() =>
            if let Ok(inner) = <#field_type as ::rustler::Decoder>::decode(term) {
                return Ok(#enum_name::#variant_name(inner));
            }
        }
    });

    crate::encode_decode_templates::decoder(
        ctx,
        TokenStream::new(),
        quote! {
            #(#variant_decoders)*
            Err(::rustler::Error::RaiseAtom("invalid_variant"))
        },
    )
}

fn gen_encoder(ctx: &Context<'_>, variants: &[&Variant]) -> TokenStream {
    let enum_name = ctx.ident;
    let variant_encoders = variants.iter().map(|variant| {
        let variant_name = &variant.ident;
        quote_spanned! { variant.span() =>
            #enum_name::#variant_name(ref inner) => ::rustler::Encoder::encode(&inner, env),
        }
    });

    crate::encode_decode_templates::encoder(
        ctx,
        TokenStream::new(),
        quote! {
            match *self {
                #(#variant_encoders)*
            }
        },
    )
}
