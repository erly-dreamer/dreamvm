//! Declare a Rust BIF callback callable from BEAM code.
//!
//! `#[bif]` registers a direct v2 (`BifCtx` / `CoreBifEnv` -> `BifRet`) or
//! `compat_v1` (`CompatNativeCall` -> `CompatOutcome`) callback into the
//! canonical `CoreBifRegistration` and `BifDeclaration` link-time registries.
//! Declare the BEAM arity explicitly: the Rust parameters describe the call
//! context and argument slice rather than repeating one parameter per BEAM
//! argument.
//!
//! ```ignore
//! use dreamvm_core_bif::{BifCtx, BifRet, BifVal};
//! use dreamvm_bif_macro::bif;
//!
//! #[bif(module = "Elixir.Example.Native", arity = 1)]
//! fn identity<'call>(
//!     _ctx: &mut BifCtx<'call>,
//!     args: &[BifVal<'call>],
//! ) -> BifRet<'call> {
//!     BifRet::ok(args[0])
//! }
//! ```
//!
//! The runtime owns reduction accounting and panic isolation. Application
//! crates that depend only on `dreamvm-native` or `rustler` have generated
//! runtime crate paths rewritten through the facade's `__private` module,
//! including when Cargo renames that dependency.

use proc_macro::TokenStream;
use proc_macro_crate::{FoundCrate, crate_name};
use proc_macro2::{Group, Span, TokenStream as TokenStream2, TokenTree};
use quote::{format_ident, quote};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::{
    Expr, ExprLit, FnArg, Ident, ItemFn, Lit, Meta, MetaNameValue, ReturnType, Token, Type,
    parse_macro_input,
};

mod module;

/// The crate-root const the statement form of `bif_module!` defines and a
/// module-less `#[bif]` defaults to.
pub(crate) const NATIVE_BIF_MODULE_CONST: &str = "__BIF_MODULE";

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Register a direct v2 (`BifCtx` / `CoreBifEnv`) or `compat_v1`
/// (`CompatNativeCall`) callback into `CoreBifRegistration`.
///
/// `arity = N` is required. `module` is a BEAM module literal or constant path;
/// when omitted it resolves to `crate::__BIF_MODULE` from `bif_module!`.
/// `name` defaults to the Rust function name. Reduction accounting is calibrated
/// automatically at runtime (`BifCtx::charge_bytes`, `charge_items`, and
/// `charge_work` remain available for explicit per-call billing).
///
/// `capability` gates stateless callbacks on a VM construction-time capability
/// tag. `visibility = "private_nif"` restricts lookup to the declaring module's
/// local NIF stub. `wants_process = true` marks callbacks that inspect live
/// process state.
#[proc_macro_attribute]
pub fn bif(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr2 = TokenStream2::from(attr);
    let user_fn = parse_macro_input!(item as ItemFn);

    match expand_bif(attr2, user_fn) {
        Ok(ts) => rewrite_for_sdk_facade(ts).into(),
        Err(e) => e.to_compile_error().into(),
    }
}

/// Bind a BEAM `module` (and optionally a `capability` tag) once for a
/// group of `#[bif]` functions.
///
/// `bif_module!` stamps the header's `module` onto each contained `#[bif]`
/// attribute that does not already carry one, then re-emits the items for the
/// ordinary `#[bif]` attribute macro to expand. A function without a `#[bif]`
/// attribute stays an ordinary function.
///
/// ```ignore
/// bif_module! {
///     module: "Elixir.MyApp.Native",
///
///     #[bif(arity = 1)]
///     fn identity<'call>(
///         _ctx: &mut BifCtx<'call>,
///         args: &[BifVal<'call>],
///     ) -> BifRet<'call> {
///         BifRet::ok(args[0])
///     }
/// }
/// ```
///
/// ## Header keys
///
/// - `module: "<erlang-module>"` (required): stamped onto every contained
///   `#[bif]` that does not carry its own `module`.
/// - `capability: "<tag>"` (optional): stamped as `capability = "<tag>"` onto
///   the same functions.
///
/// ## Statement form (one-module-per-crate)
///
/// ```ignore
/// bif_module!("prim_socket");
///
/// #[bif(arity = 1)]
/// fn echo<'call>(_ctx: &mut BifCtx<'call>, args: &[BifVal<'call>]) -> BifRet<'call> {
///     BifRet::ok(args[0])
/// }
/// ```
///
/// It emits a crate-root `const __BIF_MODULE`, and a `#[bif]` with no `module`
/// defaults to `module = crate::__BIF_MODULE`.
#[proc_macro]
pub fn bif_module(item: TokenStream) -> TokenStream {
    let is_statement = matches!(
        TokenStream2::from(item.clone()).into_iter().next(),
        Some(TokenTree::Literal(_))
    );
    if is_statement {
        return match syn::parse::<module::StatementModule>(item) {
            Ok(sm) => sm.expand().into(),
            Err(e) => e.to_compile_error().into(),
        };
    }
    let parsed = parse_macro_input!(item as module::BifModule);
    parsed.expand().into()
}

/// Route generated runtime paths through `dreamvm-native` or `rustler` when one
/// of those facades is the consumer's only DREAM dependency.
fn rewrite_for_sdk_facade(stream: TokenStream2) -> TokenStream2 {
    if matches!(
        crate_name("dreamvm-core-bif"),
        Ok(FoundCrate::Itself | FoundCrate::Name(_))
    ) {
        return stream;
    }

    for facade_pkg in ["dreamvm-native", "rustler"] {
        match crate_name(facade_pkg) {
            Ok(FoundCrate::Name(name)) => {
                let facade = Ident::new(&name, Span::call_site());
                return rewrite_runtime_paths(stream, &facade);
            }
            Ok(FoundCrate::Itself) => return stream,
            Err(_) => continue,
        }
    }

    stream
}

fn rewrite_runtime_paths(stream: TokenStream2, facade: &Ident) -> TokenStream2 {
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    let mut rewritten = TokenStream2::new();
    let mut index = 0;

    while index < tokens.len() {
        if let Some(TokenTree::Ident(name)) = tokens.get(index + 2)
            && is_colon(tokens.get(index))
            && is_colon(tokens.get(index + 1))
            && let Some(alias) = facade_alias(&name.to_string())
        {
            let alias = Ident::new(alias, name.span());
            rewritten.extend(quote! { ::#facade::__private::#alias });
            index += 3;
            continue;
        }

        match &tokens[index] {
            TokenTree::Group(group) => {
                let mut replacement = Group::new(
                    group.delimiter(),
                    rewrite_runtime_paths(group.stream(), facade),
                );
                replacement.set_span(group.span());
                rewritten.extend([TokenTree::Group(replacement)]);
            }
            token => rewritten.extend([token.clone()]),
        }
        index += 1;
    }

    rewritten
}

fn is_colon(token: Option<&TokenTree>) -> bool {
    matches!(token, Some(TokenTree::Punct(punct)) if punct.as_char() == ':')
}

fn facade_alias(crate_name: &str) -> Option<&'static str> {
    match crate_name {
        "dreamvm_core_bif" => Some("core_bif"),
        "dreamvm_core_heap" => Some("core_heap"),
        "dreamvm_core_word" => Some("core_word"),
        "dreamvm_nif" => Some("nif"),
        "dreamvm_resources" => Some("resources"),
        "erly_symbols" => Some("symbols"),
        "inventory" => Some("inventory"),
        "tokio" => Some("tokio"),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Attribute parsing
// ---------------------------------------------------------------------------

struct BifArgs {
    module: ModuleName,
    name: Option<String>,
    arity: Option<u32>,
    wants_process: bool,
    capability: Option<String>,
    visibility: Visibility,
    typed: bool,
    schedule: TypedSchedule,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TypedSchedule {
    Normal,
    DirtyCpu,
    DirtyIo,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Public,
    PrivateNif,
}

enum ModuleName {
    Literal(String),
    Path(syn::Path),
}

impl ModuleName {
    fn to_token(&self) -> TokenStream2 {
        match self {
            ModuleName::Literal(s) => quote! { #s },
            ModuleName::Path(path) => quote! { #path },
        }
    }
}

const COST_REMOVED_MSG: &str = "static `cost` attributes were replaced by automatic adaptive \
    reduction accounting; omit `cost` (or use `ctx.charge_bytes` / `ctx.charge_items` / \
    `ctx.charge_work`)";

fn parse_bif_args(attr: TokenStream2) -> syn::Result<BifArgs> {
    let parser = Punctuated::<Meta, Token![,]>::parse_terminated;
    let metas = parser.parse2(attr)?;

    let mut module: Option<ModuleName> = None;
    let mut name: Option<String> = None;
    let mut arity: Option<u32> = None;
    let mut wants_process: bool = false;
    let mut seen_charge_owner = false;
    let mut capability: Option<String> = None;
    let mut visibility = Visibility::Public;
    let mut typed = false;
    let mut schedule_raw: Option<(Lit, String)> = None;

    for meta in &metas {
        match meta {
            Meta::Path(path) if path.is_ident("typed") => {
                typed = true;
            }
            Meta::NameValue(MetaNameValue { path, .. }) if path.is_ident("cost") => {
                return Err(syn::Error::new_spanned(path, COST_REMOVED_MSG));
            }
            Meta::NameValue(MetaNameValue {
                path,
                value: Expr::Lit(ExprLit { lit, .. }),
                ..
            }) => {
                let key = path
                    .get_ident()
                    .ok_or_else(|| syn::Error::new_spanned(path, "expected a simple key"))?
                    .to_string();

                match key.as_str() {
                    "module" => {
                        if let Lit::Str(s) = lit {
                            module = Some(ModuleName::Literal(s.value()));
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "module must be a string literal or a const path",
                            ));
                        }
                    }
                    "name" => {
                        if let Lit::Str(s) = lit {
                            name = Some(s.value());
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "name must be a string literal",
                            ));
                        }
                    }
                    "arity" => {
                        if let Lit::Int(n) = lit {
                            arity = Some(n.base10_parse::<u32>()?);
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "arity must be an integer literal",
                            ));
                        }
                    }
                    "typed" => {
                        if let Lit::Bool(b) = lit {
                            typed = b.value();
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "typed must be a bare flag (`typed`) or bool literal",
                            ));
                        }
                    }
                    "wants_process" => {
                        if let Lit::Bool(b) = lit {
                            wants_process = b.value();
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "wants_process must be a bool literal (`true` or `false`)",
                            ));
                        }
                    }
                    "schedule" => {
                        if let Lit::Str(s) = lit {
                            schedule_raw = Some((lit.clone(), s.value()));
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "schedule must be \"normal\", \"dirty_cpu\", or \"dirty_io\"",
                            ));
                        }
                    }
                    "charge_owner" => {
                        if seen_charge_owner {
                            return Err(syn::Error::new_spanned(
                                path,
                                "duplicate #[bif] key `charge_owner`",
                            ));
                        }
                        seen_charge_owner = true;
                        if let Lit::Str(s) = lit {
                            match s.value().as_str() {
                                "descriptor" | "body" | "continuation" | "intercept" => {}
                                other => {
                                    return Err(syn::Error::new_spanned(
                                        lit,
                                        format!(
                                            "charge_owner must be \"descriptor\", \"body\", \
                                             \"continuation\", or \"intercept\", got {other:?}"
                                        ),
                                    ));
                                }
                            }
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "charge_owner must be a string literal (\"descriptor\", \
                                 \"body\", \"continuation\", or \"intercept\")",
                            ));
                        }
                    }
                    "capability" => {
                        if let Lit::Str(s) = lit {
                            capability = Some(s.value());
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "capability must be a string literal (a tag such as \"clock\")",
                            ));
                        }
                    }
                    "visibility" => {
                        if let Lit::Str(s) = lit {
                            visibility = match s.value().as_str() {
                                "public" => Visibility::Public,
                                "private_nif" => Visibility::PrivateNif,
                                other => {
                                    return Err(syn::Error::new_spanned(
                                        lit,
                                        format!(
                                            "visibility must be \"public\" or \"private_nif\", got {other:?}"
                                        ),
                                    ));
                                }
                            };
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "visibility must be a string literal (\"public\" or \"private_nif\")",
                            ));
                        }
                    }
                    other => {
                        return Err(syn::Error::new_spanned(
                            path,
                            format!("unknown #[bif] key `{other}`"),
                        ));
                    }
                }
            }
            Meta::NameValue(MetaNameValue {
                path,
                value: Expr::Path(expr_path),
                ..
            }) if path.is_ident("module") => {
                module = Some(ModuleName::Path(expr_path.path.clone()));
            }
            other => {
                return Err(syn::Error::new_spanned(
                    other,
                    "expected key = value pair in #[bif(...)]",
                ));
            }
        }
    }

    let schedule = match schedule_raw {
        None => TypedSchedule::Normal,
        Some((lit, ref val)) => {
            if !typed {
                return Err(syn::Error::new_spanned(
                    lit,
                    "`schedule = \"...\"` is only supported with `#[bif(..., typed)]`",
                ));
            }
            match val.as_str() {
                "normal" => TypedSchedule::Normal,
                "dirty_cpu" => TypedSchedule::DirtyCpu,
                "dirty_io" => TypedSchedule::DirtyIo,
                other => {
                    return Err(syn::Error::new_spanned(
                        lit,
                        format!(
                            "schedule must be \"normal\", \"dirty_cpu\", or \"dirty_io\", got {other:?}"
                        ),
                    ));
                }
            }
        }
    };

    let module = module.unwrap_or_else(|| {
        let const_ident = Ident::new(NATIVE_BIF_MODULE_CONST, Span::call_site());
        ModuleName::Path(syn::parse_quote!(crate::#const_ident))
    });

    Ok(BifArgs {
        module,
        name,
        arity,
        wants_process,
        capability,
        visibility,
        typed,
        schedule,
    })
}

// ---------------------------------------------------------------------------
// Macro expansion
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum TypedLeadingCtx {
    BifCtx,
    CoreBifEnv,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CallbackShape {
    V2Stateless,
    V2Env,
    CompatV1Stateless,
    CompatV1Process,
    Typed {
        leading_ctx: Option<TypedLeadingCtx>,
        inferred_arity: u32,
    },
}

fn expand_bif(attr: TokenStream2, user_fn: ItemFn) -> syn::Result<TokenStream2> {
    let args = parse_bif_args(attr)?;
    let shape = if args.typed {
        classify_typed_callback(&user_fn, args.schedule)?
    } else {
        let Some(shape) = classify_callback_shape(&user_fn, args.wants_process) else {
            return Err(syn::Error::new_spanned(
                &user_fn.sig,
                "#[bif] requires a BifCtx/CoreBifEnv -> BifRet or CompatNativeCall -> CompatOutcome callback",
            ));
        };
        shape
    };
    if (args.wants_process || args.schedule != TypedSchedule::Normal) && args.capability.is_some() {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            "capability tags require a stateless callback",
        ));
    }
    let arity = match shape {
        CallbackShape::Typed { inferred_arity, .. } => match args.arity {
            Some(explicit) if explicit != inferred_arity => {
                return Err(syn::Error::new_spanned(
                    &user_fn.sig,
                    format!(
                        "explicit `arity = {explicit}` does not match inferred BEAM arity {inferred_arity}"
                    ),
                ));
            }
            Some(explicit) => explicit,
            None => inferred_arity,
        },
        _ => args.arity.ok_or_else(|| {
            syn::Error::new_spanned(&user_fn.sig, "#[bif] requires an explicit BEAM `arity = N`")
        })?,
    };

    let resolved_name = args
        .name
        .clone()
        .unwrap_or_else(|| user_fn.sig.ident.to_string());
    let orig_name = &user_fn.sig.ident;
    let inner_name = format_ident!("{}_inner", orig_name);
    let shim_name = format_ident!("{}_shim", orig_name);
    let inner_fn = build_inner_fn(&user_fn, &inner_name);
    let shim_fn = match shape {
        CallbackShape::V2Stateless => build_v2_stateless_shim_fn(&shim_name, &inner_name, arity),
        CallbackShape::V2Env => build_v2_env_shim_fn(&shim_name, &inner_name, arity),
        CallbackShape::CompatV1Stateless => {
            build_compat_v1_stateless_shim_fn(&shim_name, &inner_name, arity)
        }
        CallbackShape::CompatV1Process => {
            build_compat_v1_process_shim_fn(&shim_name, &inner_name, arity)
        }
        CallbackShape::Typed { leading_ctx, .. } => build_typed_shim_fn(
            &user_fn,
            &shim_name,
            &inner_name,
            arity,
            leading_ctx,
            args.schedule,
        ),
    };

    let module_str = args.module.to_token();
    let bif_name_str = &resolved_name;
    let arity_val = arity;
    let upper = orig_name.to_string().to_uppercase();
    let module_const = format_ident!("{}_MODULE", upper);
    let name_const = format_ident!("{}_NAME", upper);
    let arity_const = format_ident!("{}_ARITY", upper);
    let bif_const = format_ident!("{}_BIF", upper);

    let metadata = quote! {
        /// BEAM module name for this BIF (generated by `#[bif]`).
        #[doc(hidden)]
        pub const #module_const: &str = #module_str;
        /// BEAM function name for this BIF (generated by `#[bif]`).
        #[doc(hidden)]
        pub const #name_const: &str = #bif_name_str;
        /// BEAM arity for this BIF (generated by `#[bif]`).
        #[doc(hidden)]
        pub const #arity_const: u32 = #arity_val;
        /// Typed BIF declaration used by native-wrapper interception checks
        /// (generated by `#[bif]`).
        #[doc(hidden)]
        pub const #bif_const: ::dreamvm_core_bif::BifDeclaration =
            ::dreamvm_core_bif::BifDeclaration {
                module: #module_str,
                function: #bif_name_str,
                arity: #arity_val,
                native_impl: env!("CARGO_PKG_NAME"),
            };
    };

    let declaration_submit = quote! {
        ::inventory::submit! {
            ::dreamvm_core_bif::BifDeclaration {
                module: #module_str,
                function: #bif_name_str,
                arity: #arity_val,
                native_impl: env!("CARGO_PKG_NAME"),
            }
        }
    };

    let capability_token = match &args.capability {
        Some(tag) => quote! { ::core::option::Option::Some(#tag) },
        None => quote! { ::core::option::Option::None },
    };
    let is_public_lit = matches!(args.visibility, Visibility::Public);
    let wants_process_lit =
        args.wants_process || (args.typed && args.schedule != TypedSchedule::Normal);
    let inventory_submit = quote! {
        ::inventory::submit! {
            ::dreamvm_core_bif::CoreBifRegistration {
                module: #module_str,
                function: #bif_name_str,
                arity: #arity_val,
                base_cost: 1u32,
                capability: #capability_token,
                is_public: #is_public_lit,
                wants_process: #wants_process_lit,
                func: #shim_name,
                native_impl: ::core::env!("CARGO_PKG_NAME"),
                origin: ::core::module_path!(),
            }
        }
    };

    let dev_reload_marker = quote! {
        #[allow(unexpected_cfgs)]
        const _: () = {
            #[cfg(dreamvm_dev_reload)]
            const _DREAMVM_DEV_BIF_STAMP: (&str, &str, u32) = (#module_str, #bif_name_str, #arity_val);
        };
    };

    Ok(quote! {
        #inner_fn
        #shim_fn
        #metadata
        #declaration_submit
        #inventory_submit
        #dev_reload_marker
    })
}

fn build_inner_fn(user_fn: &ItemFn, inner_name: &Ident) -> TokenStream2 {
    let vis = &user_fn.vis;
    let attrs = &user_fn.attrs;
    let inputs = &user_fn.sig.inputs;
    let generics = &user_fn.sig.generics;
    let ret = &user_fn.sig.output;
    let asyncness = &user_fn.sig.asyncness;
    let block = &user_fn.block;

    quote! {
        #(#attrs)*
        #[doc(hidden)]
        #vis #asyncness fn #inner_name #generics (#inputs) #ret
        #block
    }
}

fn build_v2_stateless_shim_fn(shim_name: &Ident, inner_name: &Ident, arity: u32) -> TokenStream2 {
    quote! {
        /// Direct v2 stateless-BIF shim generated by `#[bif]`.
        #[doc(hidden)]
        pub fn #shim_name<'ctx, 'call, 'vm>(
            env: &mut ::dreamvm_core_bif::CoreBifEnv<'ctx, 'call, 'vm>,
            args: &[::dreamvm_core_bif::BifVal<'call>],
        ) -> ::dreamvm_core_bif::BifRet<'call> {
            debug_assert_eq!(
                args.len(),
                #arity as usize,
                "v2 BIF {} called with wrong argument count",
                stringify!(#shim_name),
            );
            #inner_name(env.ctx, args)
        }
    }
}

fn build_v2_env_shim_fn(shim_name: &Ident, inner_name: &Ident, arity: u32) -> TokenStream2 {
    quote! {
        /// Direct v2 `CoreBifEnv` shim generated by `#[bif]`.
        #[doc(hidden)]
        pub fn #shim_name<'ctx, 'call, 'vm>(
            env: &mut ::dreamvm_core_bif::CoreBifEnv<'ctx, 'call, 'vm>,
            args: &[::dreamvm_core_bif::BifVal<'call>],
        ) -> ::dreamvm_core_bif::BifRet<'call> {
            debug_assert_eq!(
                args.len(),
                #arity as usize,
                "v2 env BIF {} called with wrong argument count",
                stringify!(#shim_name),
            );
            #inner_name(env, args)
        }
    }
}

fn build_compat_v1_stateless_shim_fn(
    shim_name: &Ident,
    inner_name: &Ident,
    arity: u32,
) -> TokenStream2 {
    quote! {
        /// Compat-v1 stateless-BIF shim generated by `#[bif]`.
        #[doc(hidden)]
        pub fn #shim_name<'ctx, 'call, 'vm>(
            env: &mut ::dreamvm_core_bif::CoreBifEnv<'ctx, 'call, 'vm>,
            args: &[::dreamvm_core_bif::BifVal<'call>],
        ) -> ::dreamvm_core_bif::BifRet<'call> {
            debug_assert_eq!(
                args.len(),
                #arity as usize,
                "compat-v1 BIF {} called with wrong argument count",
                stringify!(#shim_name),
            );
            ::dreamvm_core_bif::compat_v1_shim::dispatch_v1_as_core_bif(
                env,
                args,
                ::dreamvm_core_bif::compat_v1_shim::CompatV1BifKind::Stateless(#inner_name),
                ::core::option::Option::None,
            )
        }
    }
}

fn build_compat_v1_process_shim_fn(
    shim_name: &Ident,
    inner_name: &Ident,
    arity: u32,
) -> TokenStream2 {
    quote! {
        /// Compat-v1 process-BIF shim generated by `#[bif]`.
        #[doc(hidden)]
        pub fn #shim_name<'ctx, 'call, 'vm>(
            env: &mut ::dreamvm_core_bif::CoreBifEnv<'ctx, 'call, 'vm>,
            args: &[::dreamvm_core_bif::BifVal<'call>],
        ) -> ::dreamvm_core_bif::BifRet<'call> {
            debug_assert_eq!(
                args.len(),
                #arity as usize,
                "compat-v1 process BIF {} called with wrong argument count",
                stringify!(#shim_name),
            );
            ::dreamvm_core_bif::compat_v1_shim::dispatch_v1_as_core_bif(
                env,
                args,
                ::dreamvm_core_bif::compat_v1_shim::CompatV1BifKind::Process(#inner_name),
                ::core::option::Option::None,
            )
        }
    }
}

fn classify_typed_callback(
    user_fn: &ItemFn,
    schedule: TypedSchedule,
) -> syn::Result<CallbackShape> {
    if user_fn.sig.asyncness.is_some() {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            "#[bif(typed)] functions cannot be `async`",
        ));
    }
    let mut leading_ctx = None;
    let mut beam_params: Vec<&syn::PatType> = Vec::new();
    for (idx, input) in user_fn.sig.inputs.iter().enumerate() {
        let FnArg::Typed(pat_ty) = input else {
            return Err(syn::Error::new_spanned(
                input,
                "#[bif(typed)] functions cannot take `self`",
            ));
        };
        if idx == 0
            && let Some(kind) = detect_leading_ctx_kind(&pat_ty.ty)
        {
            if schedule != TypedSchedule::Normal {
                return Err(syn::Error::new_spanned(
                    pat_ty,
                    "#[bif(typed, schedule = \"dirty_...\")] runs off the scheduler and cannot borrow `&mut BifCtx` or `&mut CoreBifEnv`",
                ));
            }
            leading_ctx = Some(kind);
            continue;
        }
        if schedule != TypedSchedule::Normal && type_contains_borrowed_str_or_bytes(&pat_ty.ty) {
            return Err(syn::Error::new_spanned(
                &pat_ty.ty,
                "#[bif(typed, schedule = \"dirty_...\")] cannot borrow `&[u8]` or `&str` across off-scheduler `SPACE_DETACHED` staging; use `Bytes` or `Vec<u8>` instead",
            ));
        }
        beam_params.push(pat_ty);
    }
    let inferred_arity = u32::try_from(beam_params.len()).map_err(|_| {
        syn::Error::new_spanned(&user_fn.sig, "#[bif(typed)] supports at most 255 arguments")
    })?;
    if inferred_arity > 255 {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            "#[bif(typed)] supports at most 255 arguments",
        ));
    }
    Ok(CallbackShape::Typed {
        leading_ctx,
        inferred_arity,
    })
}

fn detect_leading_ctx_kind(ty: &Type) -> Option<TypedLeadingCtx> {
    let Type::Reference(r) = ty else {
        return None;
    };
    r.mutability?;
    if type_path_ends_with(&r.elem, "BifCtx") {
        Some(TypedLeadingCtx::BifCtx)
    } else if type_path_ends_with(&r.elem, "CoreBifEnv") || type_path_ends_with(&r.elem, "BifEnv") {
        Some(TypedLeadingCtx::CoreBifEnv)
    } else {
        None
    }
}

fn type_contains_borrowed_str_or_bytes(ty: &Type) -> bool {
    match ty {
        Type::Reference(r) => {
            if is_str_or_u8_slice(&r.elem) {
                return true;
            }
            type_contains_borrowed_str_or_bytes(&r.elem)
        }
        Type::Tuple(tup) => tup.elems.iter().any(type_contains_borrowed_str_or_bytes),
        Type::Array(arr) => type_contains_borrowed_str_or_bytes(&arr.elem),
        Type::Slice(sl) => type_contains_borrowed_str_or_bytes(&sl.elem),
        Type::Paren(p) => type_contains_borrowed_str_or_bytes(&p.elem),
        Type::Group(g) => type_contains_borrowed_str_or_bytes(&g.elem),
        Type::Path(p) => p.path.segments.iter().any(|seg| match &seg.arguments {
            syn::PathArguments::AngleBracketed(ab) => ab.args.iter().any(|arg| match arg {
                syn::GenericArgument::Type(inner) => type_contains_borrowed_str_or_bytes(inner),
                _ => false,
            }),
            _ => false,
        }),
        _ => false,
    }
}

fn is_str_or_u8_slice(ty: &Type) -> bool {
    match ty {
        Type::Path(p) => p.path.is_ident("str"),
        Type::Slice(sl) => type_path_ends_with(&sl.elem, "u8"),
        Type::Paren(p) => is_str_or_u8_slice(&p.elem),
        Type::Group(g) => is_str_or_u8_slice(&g.elem),
        _ => false,
    }
}

fn build_typed_shim_fn(
    user_fn: &ItemFn,
    shim_name: &Ident,
    inner_name: &Ident,
    arity: u32,
    leading_ctx: Option<TypedLeadingCtx>,
    schedule: TypedSchedule,
) -> TokenStream2 {
    let arity_usize = arity as usize;
    let skip_first = usize::from(leading_ctx.is_some());
    let beam_params: Vec<&syn::PatType> = user_fn
        .sig
        .inputs
        .iter()
        .skip(skip_first)
        .filter_map(|arg| match arg {
            FnArg::Typed(pt) => Some(pt),
            FnArg::Receiver(_) => None,
        })
        .collect();

    if schedule != TypedSchedule::Normal {
        let sched_variant = match schedule {
            TypedSchedule::DirtyCpu => quote!(::dreamvm_nif::typed_bif::TypedDirtySchedule::Cpu),
            TypedSchedule::DirtyIo => quote!(::dreamvm_nif::typed_bif::TypedDirtySchedule::Io),
            TypedSchedule::Normal => unreachable!(),
        };
        let mut decodes = Vec::with_capacity(beam_params.len());
        let mut call_args = Vec::with_capacity(beam_params.len());
        for (idx, param) in beam_params.iter().enumerate() {
            let ident = format_ident!("__arg_{idx}");
            let ty = &param.ty;
            decodes.push(quote! {
                let #ident: #ty = match ::dreamvm_nif::typed_bif::decode_dirty_slab_arg::<#ty>(
                    &__slabs[#idx],
                    __atoms,
                    __resources,
                ) {
                    ::core::result::Result::Ok(__v) => __v,
                    ::core::result::Result::Err(__e) => {
                        return ::dreamvm_nif::typed_bif::DirtyTypedOutcome::Err(__e);
                    }
                };
            });
            call_args.push(ident);
        }
        return quote! {
            /// Dirty `SPACE_DETACHED` typed-BIF shim generated by `#[bif(typed)]`.
            #[doc(hidden)]
            pub fn #shim_name<'ctx, 'call, 'vm>(
                __env: &mut ::dreamvm_core_bif::CoreBifEnv<'ctx, 'call, 'vm>,
                __args: &[::dreamvm_core_bif::BifVal<'call>],
            ) -> ::dreamvm_core_bif::BifRet<'call> {
                static __CALLSITE_ID: ::std::sync::OnceLock<u64> = ::std::sync::OnceLock::new();
                let __cid = *__CALLSITE_ID.get_or_init(|| {
                    ::dreamvm_nif::typed_bif::register_dirty_callsite(
                        #sched_variant,
                        #arity_usize,
                        |__slabs, __atoms, __resources| {
                            use ::dreamvm_nif::typed_bif::{
                                TypedDirtyEncodeReturn as _, TypedDirtySpecialReturn as _,
                            };
                            #(#decodes)*
                            let __out = #inner_name(#(#call_args),*);
                            let __wrap = ::dreamvm_nif::typed_bif::TypedBifOut::new(__out);
                            (&__wrap).lower_dirty_outcome(__atoms, __resources)
                        },
                    )
                });
                ::dreamvm_nif::typed_bif::run_typed_dirty_bif(__env, __args, __cid)
            }
        };
    }

    let mut decodes = Vec::with_capacity(beam_params.len());
    let mut call_args = Vec::with_capacity(beam_params.len());
    for (idx, param) in beam_params.iter().enumerate() {
        let ident = format_ident!("__arg_{idx}");
        let ty = elide_anonymous_ref_lifetimes(&param.ty);
        decodes.push(quote! {
            let #ident: #ty = match ::dreamvm_nif::typed_bif::decode_typed_bif_arg(
                &__dec,
                __args[#idx],
            ) {
                ::core::result::Result::Ok(__v) => __v,
                ::core::result::Result::Err(__e) => return ::dreamvm_core_bif::BifRet::err(__e),
            };
        });
        call_args.push(ident);
    }

    let body = match leading_ctx {
        None => {
            if beam_params.is_empty() {
                quote! {
                    let __out = #inner_name();
                }
            } else {
                quote! {
                    let __scratch = ::dreamvm_nif::core_codec::TurnByteScratch::new();
                    let __node_ctx = ::dreamvm_nif::typed_bif::TypedBifNodeCtx::from_atoms(__env.atoms);
                    let __out = {
                        let __read = __env.turn_read();
                        let __dec = ::dreamvm_nif::typed_bif::make_typed_bif_decoder(
                            &__read,
                            __env.atoms,
                            __env.resources,
                            &__scratch,
                            &__node_ctx,
                        );
                        #(#decodes)*
                        #inner_name(#(#call_args),*)
                    };
                }
            }
        }
        Some(ctx_kind) => {
            let ctx_arg = match ctx_kind {
                TypedLeadingCtx::BifCtx => quote!(&mut *__env.ctx),
                TypedLeadingCtx::CoreBifEnv => quote!(&mut *__env),
            };
            if beam_params.is_empty() {
                quote! {
                    let __out = #inner_name(#ctx_arg);
                }
            } else {
                quote! {
                    let __scratch = ::dreamvm_nif::core_codec::TurnByteScratch::new();
                    let __node_ctx = ::dreamvm_nif::typed_bif::TypedBifNodeCtx::from_atoms(__env.atoms);
                    let (#(#call_args,)*) = {
                        let __read = __env.turn_read();
                        let __dec = ::dreamvm_nif::typed_bif::make_typed_bif_decoder(
                            &__read,
                            __env.atoms,
                            __env.resources,
                            &__scratch,
                            &__node_ctx,
                        );
                        #(#decodes)*
                        (#(#call_args,)*)
                    };
                    let __out = #inner_name(#ctx_arg, #(#call_args),*);
                }
            }
        }
    };

    quote! {
        /// Direct zero-alloc typed-BIF shim generated by `#[bif(typed)]`.
        #[doc(hidden)]
        pub fn #shim_name<'ctx, 'call, 'vm>(
            __env: &mut ::dreamvm_core_bif::CoreBifEnv<'ctx, 'call, 'vm>,
            __args: &[::dreamvm_core_bif::BifVal<'call>],
        ) -> ::dreamvm_core_bif::BifRet<'call> {
            use ::dreamvm_nif::typed_bif::{
                TypedBifEncodeReturn as _, TypedBifSpecialReturn as _,
            };
            if __args.len() != #arity_usize {
                return ::dreamvm_core_bif::BifRet::err(::dreamvm_core_bif::BifErr::BadArity);
            }
            #body
            let __wrap = ::dreamvm_nif::typed_bif::TypedBifOut::new(__out);
            (&__wrap).lower_typed_bif_ret(__env)
        }
    }
}

fn elide_anonymous_ref_lifetimes(ty: &Type) -> Type {
    let mut cloned = ty.clone();
    if let Type::Reference(r) = &mut cloned
        && r.lifetime.is_some()
        && r.lifetime.as_ref().is_none_or(|lt| lt.ident != "static")
    {
        r.lifetime = None;
    }
    cloned
}

fn classify_callback_shape(user_fn: &ItemFn, wants_process: bool) -> Option<CallbackShape> {
    if has_v2_env_signature(user_fn) {
        return Some(CallbackShape::V2Env);
    }
    if wants_process {
        if has_compat_v1_process_signature(user_fn) {
            return Some(CallbackShape::CompatV1Process);
        }
        None
    } else {
        if has_v2_stateless_signature(user_fn) {
            return Some(CallbackShape::V2Stateless);
        }
        if has_compat_v1_stateless_signature(user_fn) {
            return Some(CallbackShape::CompatV1Stateless);
        }
        None
    }
}

fn has_v2_stateless_signature(user_fn: &ItemFn) -> bool {
    let mut inputs = user_fn.sig.inputs.iter();
    let Some(FnArg::Typed(ctx)) = inputs.next() else {
        return false;
    };
    let Type::Reference(ctx_ref) = ctx.ty.as_ref() else {
        return false;
    };
    if ctx_ref.mutability.is_none() || !type_path_ends_with(&ctx_ref.elem, "BifCtx") {
        return false;
    }

    let Some(FnArg::Typed(args)) = inputs.next() else {
        return false;
    };
    let Type::Reference(args_ref) = args.ty.as_ref() else {
        return false;
    };
    if args_ref.mutability.is_some()
        || !type_slice_elem_ends_with(&args_ref.elem, "BifVal")
        || inputs.next().is_some()
    {
        return false;
    }

    let ReturnType::Type(_, output) = &user_fn.sig.output else {
        return false;
    };
    type_path_ends_with(output, "BifRet")
}

fn has_v2_env_signature(user_fn: &ItemFn) -> bool {
    let mut inputs = user_fn.sig.inputs.iter();
    let Some(FnArg::Typed(env)) = inputs.next() else {
        return false;
    };
    let Type::Reference(env_ref) = env.ty.as_ref() else {
        return false;
    };
    if env_ref.mutability.is_none()
        || !(type_path_ends_with(&env_ref.elem, "CoreBifEnv")
            || type_path_ends_with(&env_ref.elem, "BifEnv"))
    {
        return false;
    }

    let Some(FnArg::Typed(args)) = inputs.next() else {
        return false;
    };
    let Type::Reference(args_ref) = args.ty.as_ref() else {
        return false;
    };
    if args_ref.mutability.is_some()
        || !type_slice_elem_ends_with(&args_ref.elem, "BifVal")
        || inputs.next().is_some()
    {
        return false;
    }

    let ReturnType::Type(_, output) = &user_fn.sig.output else {
        return false;
    };
    type_path_ends_with(output, "BifRet")
}

fn has_compat_v1_stateless_signature(user_fn: &ItemFn) -> bool {
    let mut inputs = user_fn.sig.inputs.iter();
    let Some(FnArg::Typed(call)) = inputs.next() else {
        return false;
    };
    let Type::Reference(call_ref) = call.ty.as_ref() else {
        return false;
    };
    if call_ref.mutability.is_none() || !type_path_ends_with(&call_ref.elem, "CompatNativeCall") {
        return false;
    }

    let Some(FnArg::Typed(args)) = inputs.next() else {
        return false;
    };
    if !type_path_ends_with(&args.ty, "CompatBifArgs") || inputs.next().is_some() {
        return false;
    }

    let ReturnType::Type(_, output) = &user_fn.sig.output else {
        return false;
    };
    type_path_ends_with(output, "CompatOutcome")
}

fn has_compat_v1_process_signature(user_fn: &ItemFn) -> bool {
    let mut inputs = user_fn.sig.inputs.iter();
    let Some(FnArg::Typed(caller)) = inputs.next() else {
        return false;
    };
    if !type_path_ends_with(&caller.ty, "RawWord") {
        return false;
    }

    let Some(FnArg::Typed(call)) = inputs.next() else {
        return false;
    };
    let Type::Reference(call_ref) = call.ty.as_ref() else {
        return false;
    };
    if call_ref.mutability.is_none() || !type_path_ends_with(&call_ref.elem, "CompatNativeCall") {
        return false;
    }

    let Some(FnArg::Typed(args)) = inputs.next() else {
        return false;
    };
    if !type_path_ends_with(&args.ty, "CompatBifArgs") {
        return false;
    }

    let Some(FnArg::Typed(process)) = inputs.next() else {
        return false;
    };
    let Type::Reference(process_ref) = process.ty.as_ref() else {
        return false;
    };
    if process_ref.mutability.is_none()
        || !type_path_ends_with(&process_ref.elem, "CompatProcessCtx")
        || inputs.next().is_some()
    {
        return false;
    }

    let ReturnType::Type(_, output) = &user_fn.sig.output else {
        return false;
    };
    type_path_ends_with(output, "CompatOutcome")
}

fn type_slice_elem_ends_with(ty: &Type, expected: &str) -> bool {
    match ty {
        Type::Slice(slice) => type_path_ends_with(&slice.elem, expected),
        Type::Group(group) => type_slice_elem_ends_with(&group.elem, expected),
        Type::Paren(paren) => type_slice_elem_ends_with(&paren.elem, expected),
        _ => false,
    }
}

fn type_path_ends_with(ty: &Type, expected: &str) -> bool {
    match ty {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == expected),
        Type::Group(group) => type_path_ends_with(&group.elem, expected),
        Type::Paren(paren) => type_path_ends_with(&paren.elem, expected),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn expand(attr: TokenStream2, item: ItemFn) -> String {
        expand_bif(attr, item)
            .expect("v2/compat_v1 test declaration expands")
            .to_string()
    }

    #[test]
    fn rewrites_component_paths_recursively_through_a_renamed_facade() {
        let input = quote! {
            fn generated<'ctx, 'call, 'vm>(
                env: &mut ::dreamvm_core_bif::CoreBifEnv<'ctx, 'call, 'vm>,
                args: &[::dreamvm_core_bif::BifVal<'call>],
            ) -> ::dreamvm_core_bif::BifRet<'call> {
                let _ = (
                    env,
                    args,
                    ::tokio::runtime::Handle::current(),
                    ::std::time::Duration::ZERO,
                );
                ::inventory::submit! { ::dreamvm_core_bif::BifDeclaration }
                ::inventory::submit! { ::dreamvm_core_bif::CoreBifRegistration }
            }
        };

        let output =
            rewrite_runtime_paths(input, &Ident::new("sdk", Span::call_site())).to_string();

        assert!(output.contains(":: sdk :: __private :: core_bif :: CoreBifEnv"));
        assert!(output.contains(":: sdk :: __private :: core_bif :: BifVal"));
        assert!(output.contains(":: sdk :: __private :: core_bif :: BifRet"));
        assert!(output.contains(":: sdk :: __private :: tokio :: runtime"));
        assert!(output.contains(":: sdk :: __private :: inventory :: submit"));
        assert!(output.contains(":: sdk :: __private :: core_bif :: BifDeclaration"));
        assert!(output.contains(":: sdk :: __private :: core_bif :: CoreBifRegistration"));
        assert!(output.contains(":: std :: time :: Duration"));
    }

    #[test]
    fn unsupported_signature_is_rejected() {
        let error = expand_bif(
            quote! { module = "erlang", arity = 1 },
            syn::parse_quote! { fn old(value: u32) -> u32 { value } },
        )
        .expect_err("unsupported callback signature must be rejected");
        assert!(error.to_string().contains("requires a BifCtx/CoreBifEnv"));
    }

    #[test]
    fn v2_direct_stateless_and_env_signatures_emit_core_bif_registration() {
        let stateless = expand(
            quote! { module = "erlang", name = "hd", arity = 1 },
            syn::parse_quote! {
                fn v2_hd<'call>(
                    _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                    args: &[::dreamvm_core_bif::BifVal<'call>],
                ) -> ::dreamvm_core_bif::BifRet<'call> {
                    ::dreamvm_core_bif::BifRet::ok(args[0])
                }
            },
        );
        assert!(stateless.contains(":: dreamvm_core_bif :: CoreBifRegistration"));
        assert!(stateless.contains("v2_hd_inner (env . ctx , args)"));

        let env_aware = expand(
            quote! { module = "erlang", name = "self", arity = 0, wants_process = true },
            syn::parse_quote! {
                fn v2_self<'ctx, 'call, 'vm>(
                    _env: &mut ::dreamvm_core_bif::CoreBifEnv<'ctx, 'call, 'vm>,
                    _args: &[::dreamvm_core_bif::BifVal<'call>],
                ) -> ::dreamvm_core_bif::BifRet<'call> {
                    unreachable!()
                }
            },
        );
        assert!(env_aware.contains(":: dreamvm_core_bif :: CoreBifRegistration"));
        assert!(env_aware.contains("wants_process : true"));
        assert!(env_aware.contains("v2_self_inner (env , args)"));
    }

    #[test]
    fn compat_v1_stateless_and_process_signatures_emit_core_bif_registration() {
        let stateless = expand(
            quote! { module = "erlang", name = "id", arity = 1 },
            syn::parse_quote! {
                fn compat_id<'call>(
                    call: &mut ::dreamvm_core_bif::compat_v1_shim::CompatNativeCall<'call>,
                    args: ::dreamvm_core_bif::compat_v1_shim::CompatBifArgs<'call>,
                ) -> ::dreamvm_core_bif::compat_v1_shim::CompatOutcome<'call> {
                    call.return_arg(args, 0)
                }
            },
        );
        assert!(stateless.contains(":: dreamvm_core_bif :: CoreBifRegistration"));
        assert!(stateless.contains("CompatV1BifKind :: Stateless (compat_id_inner)"));

        let proc_bif = expand(
            quote! { module = "erlang", name = "node", arity = 0, wants_process = true },
            syn::parse_quote! {
                fn compat_node<'call>(
                    _caller: ::dreamvm_core_word::RawWord,
                    call: &mut ::dreamvm_core_bif::compat_v1_shim::CompatNativeCall<'call>,
                    _args: ::dreamvm_core_bif::compat_v1_shim::CompatBifArgs<'call>,
                    _process: &mut ::dreamvm_core_bif::compat_v1_shim::CompatProcessCtx<'_>,
                ) -> ::dreamvm_core_bif::compat_v1_shim::CompatOutcome<'call> {
                    call.return_atom_str("ok")
                }
            },
        );
        assert!(proc_bif.contains(":: dreamvm_core_bif :: CoreBifRegistration"));
        assert!(proc_bif.contains("CompatV1BifKind :: Process (compat_node_inner)"));
    }

    #[test]
    fn missing_arity_and_invalid_keys_are_rejected() {
        let missing_arity = expand_bif(
            quote! { module = "erlang" },
            syn::parse_quote! {
                fn v2_probe<'call>(
                    _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                    _args: &[::dreamvm_core_bif::BifVal<'call>],
                ) -> ::dreamvm_core_bif::BifRet<'call> {
                    unreachable!()
                }
            },
        )
        .expect_err("explicit arity required");
        assert!(
            missing_arity
                .to_string()
                .contains("explicit BEAM `arity = N`")
        );

        let unknown_key = expand_bif(
            quote! { module = "erlang", arity = 1, wants_env = true },
            syn::parse_quote! {
                fn v2_probe<'call>(
                    _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                    _args: &[::dreamvm_core_bif::BifVal<'call>],
                ) -> ::dreamvm_core_bif::BifRet<'call> {
                    unreachable!()
                }
            },
        )
        .expect_err("unknown key rejected");
        assert!(unknown_key.to_string().contains("unknown #[bif] key"));

        let cost_rejected = expand_bif(
            quote! { module = "erlang", arity = 1, cost = 10 },
            syn::parse_quote! {
                fn v2_probe<'call>(
                    _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                    _args: &[::dreamvm_core_bif::BifVal<'call>],
                ) -> ::dreamvm_core_bif::BifRet<'call> {
                    unreachable!()
                }
            },
        )
        .expect_err("static cost attribute rejected");
        assert!(
            cost_rejected
                .to_string()
                .contains("adaptive reduction accounting")
        );
    }

    #[test]
    fn typed_bif_infers_arity_and_supports_dirty_schedules() {
        let pure_typed = expand(
            quote! { module = "order_rules", typed },
            syn::parse_quote! {
                pub fn service_fee(net: u64, tier: u32) -> Result<u64, u32> {
                    Ok(net + u64::from(tier))
                }
            },
        );
        assert!(pure_typed.contains("SERVICE_FEE_ARITY : u32 = 2u32"));
        assert!(pure_typed.contains("decode_typed_bif_arg"));
        assert!(pure_typed.contains("lower_typed_bif_ret"));

        let ctx_typed = expand(
            quote! { module = "order_rules", typed },
            syn::parse_quote! {
                pub fn make_adder(ctx: &mut ::dreamvm_core_bif::BifCtx<'_>, base: i64) -> i64 {
                    let _ = ctx;
                    base
                }
            },
        );
        assert!(ctx_typed.contains("MAKE_ADDER_ARITY : u32 = 1u32"));
        assert!(ctx_typed.contains("make_adder_inner (& mut * __env . ctx , __arg_0)"));

        let dirty_typed = expand(
            quote! { module = "order_rules", typed, schedule = "dirty_cpu" },
            syn::parse_quote! {
                pub fn crunch(payload: Vec<u8>) -> u64 {
                    payload.len() as u64
                }
            },
        );
        assert!(dirty_typed.contains("CRUNCH_ARITY : u32 = 1u32"));
        assert!(dirty_typed.contains("wants_process : true"));
        assert!(dirty_typed.contains("run_typed_dirty_bif"));

        let borrowed_dirty = expand_bif(
            quote! { module = "order_rules", typed, schedule = "dirty_io" },
            syn::parse_quote! {
                pub fn bad_slice(input: &str) -> usize {
                    input.len()
                }
            },
        )
        .expect_err("dirty typed BIF must reject borrowed &str");
        assert!(
            borrowed_dirty
                .to_string()
                .contains("cannot borrow `&[u8]` or `&str`")
        );
    }
}
