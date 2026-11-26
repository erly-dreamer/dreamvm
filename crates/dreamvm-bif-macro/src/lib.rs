//! Declare a Rust BIF callback callable from BEAM code.
//!
//! `#[bif]` registers a direct v2 (`BifCtx` / `CoreBifEnv` -> `BifRet`) or
//! `#[bif(typed)]` callback into the canonical `CoreBifRegistration` and
//! `BifDeclaration` link-time registries. Declare the BEAM arity explicitly: the Rust parameters describe the call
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
//! crates that depend only on `dreamvm` or `rustler` have generated
//! runtime crate paths rewritten through the facade's `__private` module,
//! including when Cargo renames that dependency; crates with a direct
//! `dreamvm-core-bif` dependency get generated paths resolved to each
//! dependency's local name. Authored callback tokens are emitted unchanged.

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

/// Register a direct v2 (`BifCtx` / `CoreBifEnv`) or `#[bif(typed)]` callback
/// into `CoreBifRegistration`.
///
/// `arity = N` is required. `module` is a BEAM module literal or constant path;
/// when omitted it resolves to `crate::__BIF_MODULE` from `bif_module!`.
/// `name` defaults to the Rust function name. Reduction accounting is calibrated
/// automatically at runtime (`BifCtx::charge_bytes`, `charge_items`, and
/// `charge_work` remain available for explicit per-call billing).
///
/// `capability = "..."` records introspection metadata on the registration (for
/// `dreamvm mcp` and surface catalogs) and does not block calls on an ordinary
/// `Vm`; runtime BIF restriction uses `SandboxSurface` / `BifVisibilityMask`
/// inside `ScriptSandbox` and `SandboxedIsolate`. `visibility = "private_nif"`
/// restricts lookup to the declaring module's local NIF stub.
/// `wants_process = true` marks callbacks that inspect live process state.
#[proc_macro_attribute]
pub fn bif(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr2 = TokenStream2::from(attr);
    let user_fn = parse_macro_input!(item as ItemFn);

    match expand_and_rewrite(attr2, user_fn) {
        Ok(ts) => ts.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

/// Expand one `#[bif]` and rewrite the runtime paths of the generated half
/// through the consumer's actual dependencies. The authored callback keeps the
/// tokens its author wrote.
fn expand_and_rewrite(attr: TokenStream2, user_fn: ItemFn) -> syn::Result<TokenStream2> {
    let (authored, generated) = expand_bif(attr, user_fn)?;
    let mut out = authored;
    out.extend(rewrite_for_sdk_facade(generated));
    Ok(out)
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
///   the same functions as introspection metadata (for `dreamvm mcp` / surface
///   catalogs; it does not block calls on an ordinary `Vm`, whereas runtime BIF
///   restriction uses `SandboxSurface` / `BifVisibilityMask`).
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

/// Route generated runtime paths through the consumer's actual dependencies.
///
/// A crate that depends only on the `dreamvm`, `dreamvm-native`, or `rustler`
/// facade gets its generated component paths rewritten through the facade's
/// `__private` module, including when Cargo renames that dependency. A crate
/// with a direct `dreamvm-core-bif` dependency keeps absolute paths, resolved
/// to each dependency's local name so renames there stay resolvable too.
fn rewrite_for_sdk_facade(stream: TokenStream2) -> TokenStream2 {
    match crate_name("dreamvm-core-bif") {
        Ok(FoundCrate::Name(_)) => {
            return rewrite_runtime_paths(stream, &direct_runtime_resolver());
        }
        Ok(FoundCrate::Itself) => return stream,
        Err(_) => {}
    }

    for facade_pkg in ["dreamvm", "dreamvm-native", "rustler"] {
        match crate_name(facade_pkg) {
            Ok(FoundCrate::Name(name)) => {
                let facade = Ident::new(&name, Span::call_site());
                return rewrite_runtime_paths(stream, &facade_runtime_resolver(&facade));
            }
            Ok(FoundCrate::Itself) => return stream,
            Err(_) => continue,
        }
    }

    stream
}

/// Maps a canonical runtime crate name to its `::facade::__private::alias` path.
fn facade_runtime_resolver(facade: &Ident) -> impl Fn(&str) -> Option<TokenStream2> + '_ {
    move |canonical| {
        facade_alias(canonical).map(|alias| {
            let alias = Ident::new(alias, Span::call_site());
            quote! { ::#facade::__private::#alias }
        })
    }
}

/// Maps a canonical runtime crate name to the consumer's resolved local
/// dependency name (left unchanged when that crate is not a direct
/// dependency).
fn direct_runtime_resolver() -> impl Fn(&str) -> Option<TokenStream2> {
    |canonical| {
        let package = canonical.replace('_', "-");
        match crate_name(&package) {
            Ok(FoundCrate::Name(name)) => {
                let ident = Ident::new(&name, Span::call_site());
                Some(quote!(::#ident))
            }
            _ => None,
        }
    }
}

fn rewrite_runtime_paths(
    stream: TokenStream2,
    resolve: &impl Fn(&str) -> Option<TokenStream2>,
) -> TokenStream2 {
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    let mut rewritten = TokenStream2::new();
    let mut index = 0;

    while index < tokens.len() {
        if let Some(TokenTree::Ident(name)) = tokens.get(index + 2)
            && is_colon(tokens.get(index))
            && is_colon(tokens.get(index + 1))
            && let Some(replacement) = resolve(&name.to_string())
        {
            rewritten.extend(replacement);
            index += 3;
            continue;
        }

        match &tokens[index] {
            TokenTree::Group(group) => {
                let mut replacement = Group::new(
                    group.delimiter(),
                    rewrite_runtime_paths(group.stream(), resolve),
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
    Path(syn::ExprPath),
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
    let mut wants_process: Option<bool> = None;
    let mut seen_charge_owner = false;
    let mut seen_typed = false;
    let mut seen_visibility = false;
    let mut capability: Option<String> = None;
    let mut visibility = Visibility::Public;
    let mut typed = false;
    let mut schedule_raw: Option<(Lit, String)> = None;

    for meta in &metas {
        match meta {
            Meta::Path(path) if path.is_ident("typed") => {
                if seen_typed {
                    return Err(syn::Error::new_spanned(
                        path,
                        "duplicate #[bif] key `typed`",
                    ));
                }
                seen_typed = true;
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
                        if module.is_some() {
                            return Err(syn::Error::new_spanned(
                                path,
                                "duplicate #[bif] key `module`",
                            ));
                        }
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
                        if name.is_some() {
                            return Err(syn::Error::new_spanned(
                                path,
                                "duplicate #[bif] key `name`",
                            ));
                        }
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
                        if arity.is_some() {
                            return Err(syn::Error::new_spanned(
                                path,
                                "duplicate #[bif] key `arity`",
                            ));
                        }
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
                        if seen_typed {
                            return Err(syn::Error::new_spanned(
                                path,
                                "duplicate #[bif] key `typed`",
                            ));
                        }
                        seen_typed = true;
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
                        if wants_process.is_some() {
                            return Err(syn::Error::new_spanned(
                                path,
                                "duplicate #[bif] key `wants_process`",
                            ));
                        }
                        if let Lit::Bool(b) = lit {
                            wants_process = Some(b.value());
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "wants_process must be a bool literal (`true` or `false`)",
                            ));
                        }
                    }
                    "schedule" => {
                        if schedule_raw.is_some() {
                            return Err(syn::Error::new_spanned(
                                path,
                                "duplicate #[bif] key `schedule`",
                            ));
                        }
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
                        if capability.is_some() {
                            return Err(syn::Error::new_spanned(
                                path,
                                "duplicate #[bif] key `capability`",
                            ));
                        }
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
                        if seen_visibility {
                            return Err(syn::Error::new_spanned(
                                path,
                                "duplicate #[bif] key `visibility`",
                            ));
                        }
                        seen_visibility = true;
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
                if module.is_some() {
                    return Err(syn::Error::new_spanned(
                        path,
                        "duplicate #[bif] key `module`",
                    ));
                }
                // Keep the whole path expression (including any qualified-self
                // prefix) so the emitted constant spells what the author wrote.
                module = Some(ModuleName::Path(expr_path.clone()));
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
        wants_process: wants_process.unwrap_or(false),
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
    Typed {
        leading_ctx: Option<TypedLeadingCtx>,
        inferred_arity: u32,
    },
}

fn expand_bif(attr: TokenStream2, user_fn: ItemFn) -> syn::Result<(TokenStream2, TokenStream2)> {
    if let Some(unsafety) = &user_fn.sig.unsafety {
        return Err(syn::Error::new_spanned(
            unsafety,
            "#[bif] callbacks cannot be `unsafe fn`: the generated shim and the VM \
             dispatcher cannot uphold a caller-side safety contract; put `unsafe` \
             blocks inside the body instead",
        ));
    }
    let args = parse_bif_args(attr)?;
    let shape = if args.typed {
        classify_typed_callback(&user_fn, args.schedule)?
    } else {
        let Some(shape) = classify_callback_shape(&user_fn, args.wants_process) else {
            return Err(syn::Error::new_spanned(
                &user_fn.sig,
                "#[bif] requires a BifCtx/CoreBifEnv -> BifRet callback",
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
        _ => {
            let arity = args.arity.ok_or_else(|| {
                syn::Error::new_spanned(
                    &user_fn.sig,
                    "#[bif] requires an explicit BEAM `arity = N`",
                )
            })?;
            if arity > 255 {
                return Err(syn::Error::new_spanned(
                    &user_fn.sig,
                    format!(
                        "BEAM supports at most 255 arguments; `arity = {arity}` cannot be registered"
                    ),
                ));
            }
            arity
        }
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

    let generated = quote! {
        #shim_fn
        #metadata
        #declaration_submit
        #inventory_submit
        #dev_reload_marker
    };
    Ok((inner_fn, generated))
}

fn build_inner_fn(user_fn: &ItemFn, inner_name: &Ident) -> TokenStream2 {
    let vis = &user_fn.vis;
    let attrs = &user_fn.attrs;
    let inputs = &user_fn.sig.inputs;
    let generics = &user_fn.sig.generics;
    // `Generics::to_tokens` prints only the parameter list, so the authored
    // where clause must be interpolated separately to survive the rename.
    let where_clause = &user_fn.sig.generics.where_clause;
    let ret = &user_fn.sig.output;
    let constness = &user_fn.sig.constness;
    let abi = &user_fn.sig.abi;
    let asyncness = &user_fn.sig.asyncness;
    let variadic = user_fn.sig.variadic.as_ref().map(|variadic| {
        if inputs.is_empty() {
            quote!(#variadic)
        } else {
            quote!(, #variadic)
        }
    });
    let block = &user_fn.block;

    quote! {
        #(#attrs)*
        #[doc(hidden)]
        #vis #constness #asyncness #abi fn #inner_name #generics (#inputs #variadic) #ret #where_clause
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
    if !wants_process && has_v2_stateless_signature(user_fn) {
        return Some(CallbackShape::V2Stateless);
    }
    None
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
        let (authored, generated) = expand_bif(attr, item).expect("v2 test declaration expands");
        let mut out = authored;
        out.extend(generated);
        out.to_string()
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

        let facade = Ident::new("sdk", Span::call_site());
        let output = rewrite_runtime_paths(input, &facade_runtime_resolver(&facade)).to_string();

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
    fn direct_dependency_rewrites_use_resolved_local_names() {
        let input = quote! {
            fn generated<'ctx, 'call, 'vm>(
                env: &mut ::dreamvm_core_bif::CoreBifEnv<'ctx, 'call, 'vm>,
            ) -> ::dreamvm_core_bif::BifRet<'call> {
                ::inventory::submit! { ::dreamvm_core_bif::CoreBifRegistration }
                ::std::time::Duration::ZERO
            }
        };
        let resolve = |canonical: &str| {
            (canonical == "dreamvm_core_bif").then(|| {
                let ident = Ident::new("bif_kit", Span::call_site());
                quote!(::#ident)
            })
        };

        let output = rewrite_runtime_paths(input, &resolve).to_string();

        assert!(output.contains(":: bif_kit :: CoreBifEnv"), "got: {output}");
        assert!(
            output.contains(":: bif_kit :: CoreBifRegistration"),
            "got: {output}"
        );
        assert!(!output.contains("dreamvm_core_bif"), "got: {output}");
        assert!(
            output.contains(":: std :: time :: Duration"),
            "got: {output}"
        );

        // This crate's own dev-dependency graph resolves the direct runtime
        // dependency, so the real resolver maps its canonical name.
        let resolved = direct_runtime_resolver()("dreamvm_core_bif")
            .expect("the direct runtime dependency resolves");
        assert_eq!(resolved.to_string(), ":: dreamvm_core_bif");
    }

    #[test]
    fn facade_rewrite_leaves_authored_callback_tokens_untouched() {
        let (authored, generated) = expand_bif(
            quote! { module = "erlang", arity = 1 },
            syn::parse_quote! {
                fn probe<'call>(
                    _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                    args: &[::dreamvm_core_bif::BifVal<'call>],
                ) -> ::dreamvm_core_bif::BifRet<'call> {
                    let _ = ::tokio::runtime::Handle::current();
                    let _ = crate::inventory::lint_scanner;
                    ::dreamvm_core_bif::BifRet::ok(args[0])
                }
            },
        )
        .expect("expands");

        let authored = authored.to_string();
        assert!(
            authored.contains(":: tokio :: runtime :: Handle"),
            "authored body must survive verbatim: {authored}"
        );
        assert!(
            authored.contains("crate :: inventory :: lint_scanner"),
            "authored body must survive verbatim: {authored}"
        );
        assert!(!authored.contains("__private"), "got: {authored}");

        let facade = Ident::new("sdk", Span::call_site());
        let rewritten =
            rewrite_runtime_paths(generated, &facade_runtime_resolver(&facade)).to_string();
        assert!(
            rewritten.contains(":: sdk :: __private :: core_bif :: CoreBifRegistration"),
            "generated registration must be rewritten: {rewritten}"
        );
        assert!(
            rewritten.contains("probe_inner (env . ctx , args)"),
            "the shim still calls the authored inner fn: {rewritten}"
        );
    }

    #[test]
    fn authored_signature_qualifiers_and_where_clause_are_preserved() {
        let expanded = expand(
            quote! { module = "erlang", arity = 2 },
            syn::parse_quote! {
                const extern "C" fn probe<'call, T: Copy>(
                    _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                    args: &[::dreamvm_core_bif::BifVal<'call>],
                ) -> ::dreamvm_core_bif::BifRet<'call>
                where
                    T: Send,
                {
                    BifRet::ok(args[0])
                }
            },
        );
        assert!(
            expanded.contains("const extern \"C\" fn probe_inner"),
            "got: {expanded}"
        );
        assert!(expanded.contains("where"), "got: {expanded}");
        assert!(expanded.contains("T : Send"), "got: {expanded}");
    }

    #[test]
    fn unsafe_bif_callbacks_are_rejected() {
        let error = expand_bif(
            quote! { module = "erlang", arity = 1 },
            syn::parse_quote! {
                unsafe fn probe<'call>(
                    _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                    _args: &[::dreamvm_core_bif::BifVal<'call>],
                ) -> ::dreamvm_core_bif::BifRet<'call> {
                    unreachable!()
                }
            },
        )
        .expect_err("unsafe callbacks must be rejected");
        assert!(
            error.to_string().contains("cannot be `unsafe fn`"),
            "got: {error}"
        );
    }

    #[test]
    fn untyped_arity_is_bounded_by_the_beam_registry_domain() {
        let error = expand_bif(
            quote! { module = "erlang", arity = 256 },
            syn::parse_quote! {
                fn probe<'call>(
                    _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                    _args: &[::dreamvm_core_bif::BifVal<'call>],
                ) -> ::dreamvm_core_bif::BifRet<'call> {
                    unreachable!()
                }
            },
        )
        .expect_err("arity above the BEAM bound must be rejected");
        assert!(error.to_string().contains("at most 255"), "got: {error}");

        let expanded = expand(
            quote! { module = "erlang", arity = 255 },
            syn::parse_quote! {
                fn probe<'call>(
                    _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                    _args: &[::dreamvm_core_bif::BifVal<'call>],
                ) -> ::dreamvm_core_bif::BifRet<'call> {
                    unreachable!()
                }
            },
        );
        assert!(
            expanded.contains("_ARITY : u32 = 255u32"),
            "got: {expanded}"
        );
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
    fn repeated_options_are_rejected_at_their_key() {
        let sig: ItemFn = syn::parse_quote! {
            fn v2_probe<'call>(
                _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                _args: &[::dreamvm_core_bif::BifVal<'call>],
            ) -> ::dreamvm_core_bif::BifRet<'call> {
                unreachable!()
            }
        };
        let repeated = [
            quote! { module = "erlang", arity = 1, module = "other" },
            quote! { module = "erlang", arity = 1, module = crate::CONFIG, module = other::MOD },
            quote! { module = "erlang", arity = 1, name = "a", name = "b" },
            quote! { module = "erlang", arity = 1, arity = 2 },
            quote! { module = "erlang", arity = 1, typed, typed = true },
            quote! { module = "erlang", arity = 1, typed = true, typed },
            quote! { module = "erlang", arity = 1, wants_process = true, wants_process = false },
            quote! {
                module = "erlang", arity = 1, typed,
                schedule = "normal", schedule = "dirty_cpu"
            },
            quote! { module = "erlang", arity = 1, capability = "a", capability = "b" },
            quote! {
                module = "erlang", arity = 1,
                visibility = "public", visibility = "private_nif"
            },
        ];
        for attr in repeated {
            let error =
                expand_bif(attr, sig.clone()).expect_err("repeated #[bif] option must be rejected");
            assert!(
                error.to_string().contains("duplicate #[bif] key"),
                "expected duplicate-key diagnostic, got: {error}"
            );
        }
    }

    #[test]
    fn qualified_module_constant_keeps_its_self_type() {
        let args = parse_bif_args(quote! {
            module = <crate::config::Limits as ModuleConst>::DEFAULT, arity = 1
        })
        .expect("qualified module const path parses");
        let emitted = args.module.to_token().to_string();
        assert!(emitted.starts_with('<'), "got: {emitted}");
        assert!(emitted.contains("as ModuleConst"), "got: {emitted}");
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
