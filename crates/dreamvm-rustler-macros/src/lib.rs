//! Rustler-compatible authoring macros that lower to DREAM's `#[bif]`.
//!
//! These are the macro half of the `rustler` compatibility shim: `#[nif]`
//! rewrites a Rustler NIF into a `#[bif]`, and `init!` binds the BEAM module
//! once at the crate root. Both emit ordinary DREAM constructs -- ADR 0003
//! keeps `#[bif]` as the canonical BIF surface; this is a pre-processor wearing
//! Rustler's names so an unmodified Rustler source file compiles on DREAM.
//!
//! The pairing works because a Rustler crate is one module per crate:
//! `init!("Mod")` defines a crate-root `const __DREAM_RUSTLER_MODULE`, and each
//! `#[nif]`-lowered `#[bif]` reads the module from that const via the
//! const-path `module = crate::__DREAM_RUSTLER_MODULE` form.

extern crate proc_macro;

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::quote;
use syn::parse::{Parse, ParseStream, Parser};
use syn::punctuated::Punctuated;
use syn::{Expr, ExprLit, ItemFn, Lit, LitStr, Meta, MetaNameValue, Token, parse_macro_input};

/// The crate-root const `init!` defines and `#[nif]` reads. A single value per
/// crate (one Rustler module per crate), so the module binds once.
const MODULE_CONST: &str = "__DREAM_RUSTLER_MODULE";

/// `#[rustler::nif]` -- lower a Rustler NIF to a DREAM `#[bif]`.
///
/// The body is unchanged. The module comes from the crate-root const `init!`
/// defines (via a const-path `#[bif]` module); `name`, `arity`, and `cost` are
/// derived by `#[bif]`. Supported options mirror the Rustler common profile:
/// `name = "..."` (a BEAM name that is not the fn ident) and
/// `schedule = "DirtyCpu" | "DirtyIo"`. Other Rustler options (resource / env
/// features) are out of scope (ADR 0025) and rejected with a clear error.
#[proc_macro_attribute]
pub fn nif(attr: TokenStream, item: TokenStream) -> TokenStream {
    let user_fn = parse_macro_input!(item as ItemFn);
    match lower_nif(attr.into(), user_fn) {
        Ok(ts) => ts.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

fn lower_nif(attr: TokenStream2, user_fn: ItemFn) -> syn::Result<TokenStream2> {
    // Extra key=value pairs spliced into the generated `#[bif(...)]`, after the
    // module. Order is irrelevant to `#[bif]`.
    let mut extra: Vec<TokenStream2> = Vec::new();

    if !attr.is_empty() {
        let metas = Punctuated::<Meta, Token![,]>::parse_terminated.parse2(attr.clone())?;
        for meta in &metas {
            let Meta::NameValue(MetaNameValue {
                path,
                value: Expr::Lit(ExprLit { lit, .. }),
                ..
            }) = meta
            else {
                return Err(syn::Error::new_spanned(
                    meta,
                    "#[nif] options are `name = \"...\"` or `schedule = \"DirtyCpu\" | \"DirtyIo\"`",
                ));
            };
            let key = path
                .get_ident()
                .map(ToString::to_string)
                .unwrap_or_default();
            match key.as_str() {
                "name" => {
                    let Lit::Str(s) = lit else {
                        return Err(syn::Error::new_spanned(
                            lit,
                            "name must be a string literal",
                        ));
                    };
                    extra.push(quote! { name = #s });
                }
                "schedule" => {
                    let Lit::Str(s) = lit else {
                        return Err(syn::Error::new_spanned(
                            lit,
                            "schedule must be a string literal (\"DirtyCpu\" or \"DirtyIo\")",
                        ));
                    };
                    let mapped = match s.value().as_str() {
                        "DirtyCpu" => "dirty_cpu",
                        "DirtyIo" => "dirty_io",
                        other => {
                            return Err(syn::Error::new_spanned(
                                lit,
                                format!(
                                    "unsupported Rustler schedule {other:?}; DREAM supports \"DirtyCpu\" and \"DirtyIo\""
                                ),
                            ));
                        }
                    };
                    extra.push(quote! { schedule = #mapped });
                }
                other => {
                    return Err(syn::Error::new_spanned(
                        path,
                        format!(
                            "#[nif({other} = ...)] is not part of the supported Rustler profile \
                             (resources, `OwnedEnv`, and dirty-cancellation options are out of \
                             scope per ADR 0025); supported options are `name` and `schedule`"
                        ),
                    ));
                }
            }
        }
    }

    // The module is read from the crate-root const `init!` defines. The `bif`
    // attribute is named through the shim's `__private` re-export so it resolves
    // in a crate that only `use rustler::...`.
    let module_const = syn::Ident::new(MODULE_CONST, proc_macro2::Span::call_site());
    Ok(quote! {
        #[::rustler::__private::bif(module = crate::#module_const #(, #extra)*)]
        #user_fn
    })
}

/// The module string carried by `init!`, ignoring any function list or options.
struct InitArgs {
    module: LitStr,
}

impl Parse for InitArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let module: LitStr = input.parse()?;
        // Rustler's `init!` also accepts `[f1, f2, ...]` and `load = ...`
        // trailing arguments. DREAM derives the function set from the module's
        // registered BIFs, so swallow and ignore whatever follows the module.
        let _rest: TokenStream2 = input.parse()?;
        Ok(InitArgs { module })
    }
}

/// `rustler::init!("Elixir.Mod")` -- bind the BEAM module once for the crate.
///
/// Emits two things:
///
/// - a crate-root `const __DREAM_RUSTLER_MODULE` that every `#[nif]` in the
///   crate reads (a Rustler crate is one module per crate, so a single const is
///   exactly right); and
/// - a module-keyed `ModuleNifInterception` registration so the wrapper's
///   `-on_load`/`load_nif` commits on DREAM. Stock BEAM would load the `.so`;
///   DREAM has no `.so` to key on (the functions are `#[bif]`s compiled into
///   the build), so the interception is keyed on the module the `init!` names.
///
/// Any function list or `load`/options are accepted and ignored -- DREAM
/// derives the function set from the module's linked BIFs.
#[proc_macro]
pub fn init(input: TokenStream) -> TokenStream {
    let InitArgs { module } = parse_macro_input!(input as InitArgs);
    let module_const = syn::Ident::new(MODULE_CONST, proc_macro2::Span::call_site());
    quote! {
        /// The BEAM module this Rustler crate's NIFs are served under
        /// (generated by `rustler::init!`).
        #[doc(hidden)]
        pub const #module_const: &str = #module;

        // Register the module-keyed load_nif interception (commit 3). The
        // provenance/version are the consuming crate's own -- advisory only for
        // a module-keyed entry, since there is no external `.so` ABI to
        // range-check. Reached through the shim's `__private` re-exports so a
        // crate that depends only on `rustler` still registers it.
        ::rustler::__private::inventory::submit! {
            ::rustler::__private::code_server::nif_interception::ModuleNifInterception {
                module: #module,
                native_impl: env!("CARGO_PKG_NAME"),
                verified_against:
                    ::rustler::__private::code_server::nif_interception::VerifiedAgainst {
                        provenance: concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION")),
                        min: env!("CARGO_PKG_VERSION"),
                        max: env!("CARGO_PKG_VERSION"),
                    },
            }
        }
    }
    .into()
}
