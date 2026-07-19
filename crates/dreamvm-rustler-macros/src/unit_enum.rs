use proc_macro2::{Span, TokenStream};
use quote::{quote, quote_spanned};
use syn::{Data, Fields, Ident, Variant, spanned::Spanned};

use crate::context::Context;

pub(crate) fn transcoder_decorator(ast: &syn::DeriveInput) -> syn::Result<TokenStream> {
    let ctx = Context::from_ast(ast)?;
    let variants = match &ast.data {
        Data::Enum(_) => ctx.variants.as_deref().unwrap_or_default(),
        _ => {
            return Err(syn::Error::new_spanned(
                ast,
                "NifUnitEnum can only be derived for an enum",
            ));
        }
    };

    for variant in variants {
        if !matches!(variant.fields, Fields::Unit) {
            return Err(syn::Error::new_spanned(
                variant,
                "NifUnitEnum requires every variant to be a unit variant",
            ));
        }
    }

    let atoms = variants.iter().map(|variant| {
        let atom_name = Context::ident_to_atom_name(&variant.ident);
        let atom_fun = Context::ident_to_atom_fun(&variant.ident);
        quote! {
            #atom_fun = #atom_name,
        }
    });
    let atoms_module_name = ctx.atoms_module_name(Span::call_site());
    let decoder = if ctx.decode() {
        gen_decoder(&ctx, variants, &atoms_module_name)
    } else {
        TokenStream::new()
    };
    let encoder = if ctx.encode() {
        gen_encoder(&ctx, variants, &atoms_module_name)
    } else {
        TokenStream::new()
    };

    Ok(quote! {
        #[allow(non_snake_case)]
        mod #atoms_module_name {
            ::rustler::atoms! {
                #(#atoms)*
            }
        }

        #decoder
        #encoder
    })
}

fn gen_decoder(ctx: &Context<'_>, variants: &[&Variant], atoms_module_name: &Ident) -> TokenStream {
    let enum_name = ctx.ident;
    let variant_decoders = variants.iter().map(|variant| {
        let variant_ident = &variant.ident;
        let atom_fun = Context::ident_to_atom_fun(variant_ident);
        quote_spanned! { variant.span() =>
            if value == #atom_fun() {
                return Ok(#enum_name::#variant_ident);
            }
        }
    });

    crate::encode_decode_templates::decoder(
        ctx,
        quote! {
            use #atoms_module_name::*;

            let value = ::rustler::types::atom::Atom::from_term(term)?;
            #(#variant_decoders)*
            Err(::rustler::Error::RaiseAtom("invalid_variant"))
        },
    )
}

fn gen_encoder(ctx: &Context<'_>, variants: &[&Variant], atoms_module_name: &Ident) -> TokenStream {
    let enum_name = ctx.ident;
    let variant_encoders = variants.iter().map(|variant| {
        let variant_ident = &variant.ident;
        let atom_fun = Context::ident_to_atom_fun(variant_ident);
        quote_spanned! { variant.span() =>
            #enum_name::#variant_ident => ::rustler::Encoder::encode(&#atom_fun(), env),
        }
    });

    crate::encode_decode_templates::encoder(
        ctx,
        quote! {
            use #atoms_module_name::*;

            match *self {
                #(#variant_encoders)*
            }
        },
    )
}
