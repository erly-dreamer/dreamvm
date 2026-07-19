use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::{GenericArgument, PathSegment, TraitBound};

use crate::context::Context;

pub(crate) fn decoder(ctx: &Context<'_>, inner: TokenStream) -> TokenStream {
    let ident = ctx.ident;
    let (_, ty_generics, _) = ctx.generics.split_for_impl();

    let mut impl_generics = ctx.generics.clone();
    let decode_lifetime = syn::Lifetime::new("'__rustler_decode_lifetime", Span::call_site());
    impl_generics
        .params
        .push(syn::GenericParam::Lifetime(syn::LifetimeParam::new(
            decode_lifetime.clone(),
        )));

    let where_clause = impl_generics.make_where_clause();
    for lifetime in &ctx.lifetimes {
        let mut lifetime_bounds = syn::punctuated::Punctuated::new();
        lifetime_bounds.push(lifetime.clone());
        where_clause.predicates.push(
            syn::PredicateLifetime {
                lifetime: decode_lifetime.clone(),
                colon_token: Default::default(),
                bounds: lifetime_bounds,
            }
            .into(),
        );

        let mut decode_bounds = syn::punctuated::Punctuated::new();
        decode_bounds.push(decode_lifetime.clone());
        where_clause.predicates.push(
            syn::PredicateLifetime {
                lifetime: lifetime.clone(),
                colon_token: Default::default(),
                bounds: decode_bounds,
            }
            .into(),
        );
    }

    for type_parameter in &ctx.type_parameters {
        let mut bounds = syn::punctuated::Punctuated::new();
        bounds.push(decode_lifetime.clone().into());
        bounds.push(syn::TypeParamBound::Trait(TraitBound {
            paren_token: None,
            modifier: syn::TraitBoundModifier::None,
            lifetimes: None,
            path: syn::Path {
                leading_colon: Some(Default::default()),
                segments: [
                    PathSegment {
                        ident: syn::Ident::new("rustler", Span::call_site()),
                        arguments: syn::PathArguments::None,
                    },
                    PathSegment {
                        ident: syn::Ident::new("Decoder", Span::call_site()),
                        arguments: syn::PathArguments::AngleBracketed(
                            syn::AngleBracketedGenericArguments {
                                colon2_token: None,
                                lt_token: Default::default(),
                                args: std::iter::once(GenericArgument::Lifetime(
                                    decode_lifetime.clone(),
                                ))
                                .collect(),
                                gt_token: Default::default(),
                            },
                        ),
                    },
                ]
                .into_iter()
                .collect(),
            },
        }));
        where_clause.predicates.push(
            syn::PredicateType {
                lifetimes: None,
                bounded_ty: syn::Type::Path(syn::TypePath {
                    qself: None,
                    path: type_parameter.ident.clone().into(),
                }),
                colon_token: Default::default(),
                bounds,
            }
            .into(),
        );
    }

    let (impl_generics, _, where_clause) = impl_generics.split_for_impl();
    quote! {
        impl #impl_generics ::rustler::Decoder<'__rustler_decode_lifetime>
            for #ident #ty_generics #where_clause
        {
            #[allow(clippy::needless_borrow)]
            fn decode(
                term: ::rustler::Term<'__rustler_decode_lifetime>,
            ) -> ::rustler::NifResult<Self> {
                #inner
            }
        }
    }
}

pub(crate) fn encoder(ctx: &Context<'_>, inner: TokenStream) -> TokenStream {
    let ident = ctx.ident;
    let mut generics = ctx.generics.clone();
    let where_clause = generics.make_where_clause();

    for type_parameter in &ctx.type_parameters {
        let mut bounds = syn::punctuated::Punctuated::new();
        bounds.push(syn::TypeParamBound::Trait(TraitBound {
            paren_token: None,
            modifier: syn::TraitBoundModifier::None,
            lifetimes: None,
            path: syn::Path {
                leading_colon: Some(Default::default()),
                segments: [
                    PathSegment {
                        ident: syn::Ident::new("rustler", Span::call_site()),
                        arguments: syn::PathArguments::None,
                    },
                    PathSegment {
                        ident: syn::Ident::new("Encoder", Span::call_site()),
                        arguments: syn::PathArguments::None,
                    },
                ]
                .into_iter()
                .collect(),
            },
        }));
        where_clause.predicates.push(
            syn::PredicateType {
                lifetimes: None,
                bounded_ty: syn::Type::Path(syn::TypePath {
                    qself: None,
                    path: type_parameter.ident.clone().into(),
                }),
                colon_token: Default::default(),
                bounds,
            }
            .into(),
        );
    }

    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    quote! {
        impl #impl_generics ::rustler::Encoder for #ident #ty_generics #where_clause {
            #[allow(clippy::needless_borrow)]
            fn encode<'__rustler_encode_lifetime>(
                &self,
                env: ::rustler::Env<'__rustler_encode_lifetime>,
            ) -> ::rustler::Term<'__rustler_encode_lifetime> {
                #inner
            }
        }
    }
}
