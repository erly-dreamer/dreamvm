//! The `bif_module!` grouping construct.
//!
//! `bif_module!` binds a BEAM `module` (and optionally an ADR 0036
//! `capability`) once for a group of `#[bif]` functions. It is a
//! *pre-processor*, not a competing BIF surface: it stamps the header keys onto
//! each contained `#[bif]` attribute that does not already carry them, then
//! re-emits the items for the ordinary `#[bif]` attribute macro to expand. ADR
//! 0003 keeps `#[bif]` as *the* canonical BIF surface; this only removes the
//! per-function repetition of the module string.
//!
//! A function without a `#[bif]` attribute is emitted unchanged -- the block
//! never turns a bare `fn` into a BIF, so the BEAM surface stays auditable at a
//! glance (the anti-pattern `#[bif]` was chosen over: "every `pub fn` is
//! secretly a BIF").

use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Attribute, Ident, Item, LitStr, Meta, Token};

/// A parsed `bif_module!` invocation: a leading `key: value,` header followed
/// by the items whose `#[bif]` attributes the header stamps.
pub(crate) struct BifModule {
    module: LitStr,
    capability: Option<LitStr>,
    items: Vec<Item>,
}

impl Parse for BifModule {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let mut module: Option<LitStr> = None;
        let mut capability: Option<LitStr> = None;

        // Header: a leading run of `key: "value",` (or `key = "value",`) pairs.
        // A top-level Rust item never opens with an identifier followed by `:`
        // or `=` (items start with a keyword, `#`, or `ident!`), so this
        // unambiguously separates the header from the stamped items.
        while input.peek(Ident) && (input.peek2(Token![:]) || input.peek2(Token![=])) {
            let key: Ident = input.parse()?;
            if input.peek(Token![:]) {
                input.parse::<Token![:]>()?;
            } else {
                input.parse::<Token![=]>()?;
            }
            let value: LitStr = input.parse()?;
            input.parse::<Token![,]>()?;
            match key.to_string().as_str() {
                "module" => module = Some(value),
                "capability" => capability = Some(value),
                other => {
                    return Err(syn::Error::new_spanned(
                        &key,
                        format!(
                            "unknown bif_module! header key `{other}`; expected `module` or `capability`"
                        ),
                    ));
                }
            }
        }

        let module =
            module.ok_or_else(|| input.error("bif_module! requires a `module: \"...\"` header"))?;

        let mut items = Vec::new();
        while !input.is_empty() {
            items.push(input.parse::<Item>()?);
        }

        Ok(BifModule {
            module,
            capability,
            items,
        })
    }
}

impl BifModule {
    pub(crate) fn expand(mut self) -> TokenStream2 {
        for item in &mut self.items {
            if let Item::Fn(f) = item {
                for attr in &mut f.attrs {
                    if attr.path().is_ident("bif")
                        && let Err(e) = stamp_bif_attr(attr, &self.module, self.capability.as_ref())
                    {
                        return e.to_compile_error();
                    }
                }
            }
        }
        let items = &self.items;
        quote! { #(#items)* }
    }
}

/// Splice the block's hoisted keys into one `#[bif]` attribute.
///
/// Prepends `module` (and `capability` when the header carries one) only when
/// the attribute does not already spell that key, so an explicit per-fn value
/// wins. A bare `#[bif]` becomes `#[bif(module = "...")]`; a `#[bif(cost = ...)]`
/// gains the module ahead of its own args. The result is an ordinary `#[bif]`
/// attribute the compiler expands in the usual way.
fn stamp_bif_attr(
    attr: &mut Attribute,
    module: &LitStr,
    capability: Option<&LitStr>,
) -> syn::Result<()> {
    let metas: Punctuated<Meta, Token![,]> = match &attr.meta {
        Meta::Path(_) => Punctuated::new(),
        Meta::List(_) => attr.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?,
        Meta::NameValue(nv) => {
            return Err(syn::Error::new_spanned(
                nv,
                "#[bif] inside bif_module! takes `#[bif]` or `#[bif(...)]`, not a name-value form",
            ));
        }
    };

    let has_module = metas.iter().any(|m| m.path().is_ident("module"));
    let has_capability = metas.iter().any(|m| m.path().is_ident("capability"));

    // Hoisted keys the site did not already spell, prepended ahead of its own.
    let mut prefix: Vec<Meta> = Vec::new();
    if !has_module {
        prefix.push(syn::parse_quote!(module = #module));
    }
    if let Some(cap) = capability
        && !has_capability
    {
        prefix.push(syn::parse_quote!(capability = #cap));
    }

    // The site already spelled every hoisted key; leave it untouched.
    if prefix.is_empty() {
        return Ok(());
    }

    let mut rebuilt: Punctuated<Meta, Token![,]> = Punctuated::new();
    for meta in prefix {
        rebuilt.push(meta);
    }
    for meta in metas {
        rebuilt.push(meta);
    }

    attr.meta = syn::parse_quote!(bif(#rebuilt));
    Ok(())
}
