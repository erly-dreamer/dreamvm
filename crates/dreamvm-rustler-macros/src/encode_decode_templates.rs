use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::{GenericArgument, Ident, PathSegment, TraitBound};

use crate::context::Context;

fn fresh_lifetime(ctx: &Context<'_>, base: &str) -> syn::Lifetime {
    let mut candidate = base.to_owned();
    let mut suffix = 0_usize;
    while ctx.used_lifetimes.contains(&candidate) {
        candidate = format!("{base}_{suffix}");
        suffix += 1;
    }
    syn::Lifetime::new(&format!("'{candidate}"), Span::call_site())
}

/// The generated atom helper module, declared inside each generated `encode`
/// or `decode` body so that impl headers and `where` clauses resolve in the
/// caller's scope and a caller item named like the helper is never shadowed.
pub(crate) fn atoms_module_decl(name: &Ident, atom_defs: &[TokenStream]) -> TokenStream {
    quote! {
        #[allow(non_snake_case)]
        mod #name {
            ::rustler::atoms! {
                #(#atom_defs)*
            }
        }
    }
}

pub(crate) fn decoder(
    ctx: &Context<'_>,
    atoms_module: TokenStream,
    inner: TokenStream,
) -> TokenStream {
    let ident = ctx.ident;
    let (_, ty_generics, _) = ctx.generics.split_for_impl();

    let mut impl_generics = ctx.generics.clone();
    let decode_lifetime = fresh_lifetime(ctx, "__rustler_decode_lifetime");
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
        impl #impl_generics ::rustler::Decoder<#decode_lifetime>
            for #ident #ty_generics #where_clause
        {
            #[allow(clippy::needless_borrow)]
            fn decode(
                term: ::rustler::Term<#decode_lifetime>,
            ) -> ::rustler::NifResult<Self> {
                // The atom helper module is declared inside the method body so
                // impl headers and where clauses above resolve in the caller's
                // scope and never see the generated module's name.
                #atoms_module
                #inner
            }
        }
    }
}

pub(crate) fn encoder(
    ctx: &Context<'_>,
    atoms_module: TokenStream,
    inner: TokenStream,
) -> TokenStream {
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

    let encode_lifetime = fresh_lifetime(ctx, "__rustler_encode_lifetime");
    let (impl_generics, ty_generics, where_clause) = generics.split_for_impl();
    quote! {
        impl #impl_generics ::rustler::Encoder for #ident #ty_generics #where_clause {
            #[allow(clippy::needless_borrow)]
            fn encode<#encode_lifetime>(
                &self,
                env: ::rustler::Env<#encode_lifetime>,
            ) -> ::rustler::Term<#encode_lifetime> {
                // The atom helper module is declared inside the method body so
                // impl headers and where clauses above resolve in the caller's
                // scope and never see the generated module's name.
                #atoms_module
                #inner
            }
        }
    }
}
