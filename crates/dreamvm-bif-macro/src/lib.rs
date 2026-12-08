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
//! The runtime owns reduction accounting and panic isolation. Generated code
//! interpolates runtime paths resolved from the consumer's dependency graph at
//! expansion time: a direct `dreamvm-core-bif` dependency (including a Cargo
//! rename of it) supplies the component paths, while a consumer depending only
//! on the `dreamvm` or `rustler` facade routes them through
//! the facade's `__private` module. Authored callback tokens are emitted
//! unchanged - the macro never scans or rewrites them.

use proc_macro::TokenStream;
use proc_macro_crate::{FoundCrate, crate_name};
use proc_macro2::{Span, TokenStream as TokenStream2, TokenTree};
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

/// Register a direct v2 (`BifCtx` / `CoreBifEnv`), lexical/dirty `#[bif(typed)]`,
/// or same-pid reentrant `#[bif(typed)]` callback into `CoreBifRegistration`.
///
/// Untyped callbacks require explicit `arity = N`. `#[bif(typed)]` callbacks
/// infer arity from their value parameters (excluding any leading context
/// parameter); when `arity = N` is also supplied it must match the inferred
/// count. `module` is a BEAM module literal or constant path; when omitted it
/// resolves to `crate::__BIF_MODULE` from `bif_module!`. `name` defaults to the
/// Rust function name. Reduction accounting is calibrated automatically at
/// runtime (`BifCtx::charge_bytes`, `charge_items`, and `charge_work` remain
/// available for explicit per-call billing).
///
/// Same-pid reentrant `#[bif(typed)]` forms take an owned, `Send + 'static`
/// argument list after a leading `&mut` branded context parameter:
/// - `async fn f(cx: &mut BifAsyncCtx<'_>, ...)` (with omitted `schedule` or
///   `schedule = "async"`),
/// - `schedule = "fiber"` on `fn f(cx: &mut BifFiberCtx<'_>, ...)`,
/// - `schedule = "thread"` on `fn f(cx: &mut BifThreadCtx<'_>, ...)`.
///
/// Reentrant callbacks accept optional `error_info = "<module>"` to attach a
/// companion error-info module name to native `BifErr` raises. `capability = "..."`
/// is rejected on reentrant callbacks (configure runtime admission via
/// `SandboxPolicy::{allow_reentrant_bifs, allow_reentrant_thread_bifs}`).
///
/// For stateless non-reentrant callbacks, `capability = "..."` records
/// introspection metadata on the registration (for `dreamvm mcp` and surface
/// catalogs) and does not block calls on an ordinary `Vm`; runtime BIF
/// restriction uses `SandboxSurface` / `BifVisibilityMask` inside
/// `ScriptSandbox` and `SandboxedIsolate`. `visibility = "private_nif"`
/// restricts lookup to the declaring module's local NIF stub.
/// `wants_process = true` marks callbacks that inspect live process state.
#[proc_macro_attribute]
pub fn bif(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr2 = TokenStream2::from(attr);
    let user_fn = parse_macro_input!(item as ItemFn);

    let paths = resolved_runtime_paths();
    match expand_bif(attr2, user_fn, &paths) {
        Ok(ts) => ts.into(),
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

/// The absolute runtime paths generated code references, resolved through the
/// consumer's actual dependencies once per expansion. Generated quotes
/// interpolate these directly, so authored callback tokens are never scanned
/// or rewritten.
#[derive(Clone)]
struct RuntimePaths {
    bif: TokenStream2,
    nif: TokenStream2,
    word: TokenStream2,
    inventory: TokenStream2,
    reentrant: TokenStream2,
}

/// The identifier a dependency is reachable under at the consumer. Cargo
/// aliases may be Rust keywords (`type = { package = "..." }`), which only
/// resolve in source as raw identifiers (`r#type`).
fn dependency_ident(name: &str) -> Ident {
    match syn::parse_str::<syn::Ident>(name) {
        Ok(ident) => ident,
        Err(_) => Ident::new_raw(name, Span::call_site()),
    }
}

/// Resolves one direct dependency to its local name, falling back to the
/// canonical crate path when the package is not a dependency. Expanding
/// inside that crate itself also keeps the canonical path: a crate's own name
/// resolves through the extern prelude.
fn resolved_crate_path(package: &str, canonical: &str) -> TokenStream2 {
    match crate_name(package) {
        Ok(FoundCrate::Name(name)) => {
            let ident = dependency_ident(&name);
            quote!(::#ident)
        }
        _ => {
            let ident = Ident::new(canonical, Span::call_site());
            quote!(::#ident)
        }
    }
}

fn resolved_runtime_paths() -> RuntimePaths {
    // A direct `dreamvm-core-bif` dependency (possibly renamed) resolves
    // every runtime path to its own dependency's local name.
    if crate_name("dreamvm-core-bif").is_ok() {
        let reentrant = match crate_name("dreamvm") {
            Ok(FoundCrate::Name(name)) => {
                let facade = dependency_ident(&name);
                quote!(::#facade::__private::reentrant)
            }
            Ok(FoundCrate::Itself) => quote!(::dreamvm::__private::reentrant),
            Err(_) if crate_name("dreamvm-host-runtime").is_ok() => {
                let host = resolved_crate_path("dreamvm-host-runtime", "dreamvm_host_runtime");
                quote!(#host::reentrant_bif)
            }
            Err(_) => quote!(::dreamvm::__private::reentrant),
        };
        return RuntimePaths {
            bif: resolved_crate_path("dreamvm-core-bif", "dreamvm_core_bif"),
            nif: resolved_crate_path("dreamvm-nif", "dreamvm_nif"),
            word: resolved_crate_path("dreamvm-core-word", "dreamvm_core_word"),
            inventory: resolved_crate_path("inventory", "inventory"),
            reentrant,
        };
    }

    // Facade-only consumers route every runtime path through the facade's
    // `__private` module, including when Cargo renames that dependency.
    for facade_pkg in ["dreamvm", "rustler"] {
        if let Ok(FoundCrate::Name(name)) = crate_name(facade_pkg) {
            let facade = dependency_ident(&name);
            return RuntimePaths {
                bif: quote!(::#facade::__private::core_bif),
                nif: quote!(::#facade::__private::nif),
                word: quote!(::#facade::__private::core_word),
                inventory: quote!(::#facade::__private::inventory),
                reentrant: quote!(::#facade::__private::reentrant),
            };
        }
    }

    RuntimePaths {
        bif: quote!(::dreamvm_core_bif),
        nif: quote!(::dreamvm_nif),
        word: quote!(::dreamvm_core_word),
        inventory: quote!(::inventory),
        reentrant: quote!(::dreamvm::__private::reentrant),
    }
}

// ---------------------------------------------------------------------------
// Attribute parsing
// ---------------------------------------------------------------------------

struct BifArgs {
    module: ModuleName,
    name: Option<String>,
    arity: Option<u32>,
    wants_process: Option<bool>,
    capability: Option<(Lit, String)>,
    visibility: Visibility,
    typed: bool,
    schedule: Option<(Lit, ParsedSchedule)>,
    error_info: Option<(Lit, String)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TypedSchedule {
    Normal,
    DirtyCpu,
    DirtyIo,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReentrantSchedule {
    Async,
    Fiber,
    Thread,
}

impl ReentrantSchedule {
    fn ctx_type_name(self) -> &'static str {
        match self {
            Self::Async => "BifAsyncCtx",
            Self::Fiber => "BifFiberCtx",
            Self::Thread => "BifThreadCtx",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ParsedSchedule {
    Typed(TypedSchedule),
    Reentrant(ReentrantSchedule),
}

impl ParsedSchedule {
    fn as_str(self) -> &'static str {
        match self {
            Self::Typed(TypedSchedule::Normal) => "normal",
            Self::Typed(TypedSchedule::DirtyCpu) => "dirty_cpu",
            Self::Typed(TypedSchedule::DirtyIo) => "dirty_io",
            Self::Reentrant(ReentrantSchedule::Async) => "async",
            Self::Reentrant(ReentrantSchedule::Fiber) => "fiber",
            Self::Reentrant(ReentrantSchedule::Thread) => "thread",
        }
    }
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
    let mut capability: Option<(Lit, String)> = None;
    let mut visibility = Visibility::Public;
    let mut typed = false;
    let mut schedule_raw: Option<(Lit, String)> = None;
    let mut error_info: Option<(Lit, String)> = None;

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
                                "schedule must be \"normal\", \"dirty_cpu\", \"dirty_io\", \
                                 \"async\", \"fiber\", or \"thread\"",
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
                            capability = Some((lit.clone(), s.value()));
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "capability must be a string literal (a tag such as \"clock\")",
                            ));
                        }
                    }
                    "error_info" => {
                        if error_info.is_some() {
                            return Err(syn::Error::new_spanned(
                                path,
                                "duplicate #[bif] key `error_info`",
                            ));
                        }
                        if let Lit::Str(s) = lit {
                            error_info = Some((lit.clone(), s.value()));
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "error_info must be a string literal naming a companion module",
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
        None => None,
        Some((lit, ref val)) => {
            let parsed = match val.as_str() {
                "normal" => ParsedSchedule::Typed(TypedSchedule::Normal),
                "dirty_cpu" => ParsedSchedule::Typed(TypedSchedule::DirtyCpu),
                "dirty_io" => ParsedSchedule::Typed(TypedSchedule::DirtyIo),
                "async" => ParsedSchedule::Reentrant(ReentrantSchedule::Async),
                "fiber" => ParsedSchedule::Reentrant(ReentrantSchedule::Fiber),
                "thread" => ParsedSchedule::Reentrant(ReentrantSchedule::Thread),
                other => {
                    if !typed {
                        return Err(syn::Error::new_spanned(
                            lit,
                            "`schedule = \"...\"` is only supported with `#[bif(..., typed)]`",
                        ));
                    }
                    return Err(syn::Error::new_spanned(
                        lit,
                        format!(
                            "schedule must be \"normal\", \"dirty_cpu\", \"dirty_io\", \
                             \"async\", \"fiber\", or \"thread\", got {other:?}"
                        ),
                    ));
                }
            };
            if !typed {
                let msg = match parsed {
                    ParsedSchedule::Reentrant(_) => {
                        "reentrant #[bif] requires `typed`; add `typed` to `#[bif(..., typed)]`"
                    }
                    ParsedSchedule::Typed(_) => {
                        "`schedule = \"...\"` is only supported with `#[bif(..., typed)]`"
                    }
                };
                return Err(syn::Error::new_spanned(lit, msg));
            }
            Some((lit, parsed))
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
        error_info,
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
        schedule: TypedSchedule,
        inferred_arity: u32,
    },
    Reentrant {
        schedule: ReentrantSchedule,
        inferred_arity: u32,
    },
}

fn expand_bif(
    attr: TokenStream2,
    user_fn: ItemFn,
    paths: &RuntimePaths,
) -> syn::Result<TokenStream2> {
    if let Some(unsafety) = &user_fn.sig.unsafety {
        return Err(syn::Error::new_spanned(
            unsafety,
            "#[bif] callbacks cannot be `unsafe fn`: the generated shim and the VM \
             dispatcher cannot uphold a caller-side safety contract; put `unsafe` \
             blocks inside the body instead",
        ));
    }
    if let Some(variadic) = &user_fn.sig.variadic {
        return Err(syn::Error::new_spanned(
            variadic,
            "#[bif] callbacks cannot be variadic: the BEAM argument count is fixed \
             by `arity` and arrives as one `&[BifVal]` slice",
        ));
    }
    let bif = &paths.bif;
    let inventory = &paths.inventory;
    let args = parse_bif_args(attr)?;
    if !args.typed
        && let Some(asyncness) = &user_fn.sig.asyncness
    {
        return Err(syn::Error::new_spanned(
            asyncness,
            "reentrant #[bif] requires `typed`; add `typed` to `#[bif(..., typed)]`",
        ));
    }
    let shape = if args.typed {
        classify_typed_callback(&user_fn, args.schedule.as_ref())?
    } else {
        let Some(shape) = classify_callback_shape(&user_fn, args.wants_process.unwrap_or(false))
        else {
            return Err(syn::Error::new_spanned(
                &user_fn.sig,
                "#[bif] requires a BifCtx/CoreBifEnv -> BifRet callback",
            ));
        };
        shape
    };
    match shape {
        CallbackShape::Reentrant { .. } => {
            if let Some((lit, _)) = &args.capability {
                return Err(syn::Error::new_spanned(
                    lit,
                    "reentrant #[bif(typed)] callbacks do not support `capability = \"...\"`; \
                     use `SandboxPolicy::{allow_reentrant_bifs, allow_reentrant_thread_bifs}` \
                     to control runtime admission",
                ));
            }
            if args.wants_process == Some(false) {
                return Err(syn::Error::new_spanned(
                    &user_fn.sig,
                    "reentrant #[bif(typed)] callbacks always run with live process context \
                     (`wants_process = true`); omit `wants_process = false`",
                ));
            }
        }
        _ => {
            if let Some((lit, _)) = &args.error_info {
                return Err(syn::Error::new_spanned(
                    lit,
                    "`error_info = \"...\"` is only supported on reentrant #[bif(typed)] \
                     callbacks (`async fn`, `schedule = \"fiber\"`, or `schedule = \"thread\"`)",
                ));
            }
            let non_normal_typed = matches!(
                shape,
                CallbackShape::Typed {
                    schedule: TypedSchedule::DirtyCpu | TypedSchedule::DirtyIo,
                    ..
                }
            );
            if (args.wants_process.unwrap_or(false) || non_normal_typed)
                && args.capability.is_some()
            {
                return Err(syn::Error::new_spanned(
                    &user_fn.sig,
                    "capability tags require a stateless callback",
                ));
            }
        }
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
        CallbackShape::Reentrant {
            schedule,
            inferred_arity,
        } => match args.arity {
            Some(explicit) if explicit > 255 => {
                return Err(syn::Error::new_spanned(
                    &user_fn.sig,
                    format!(
                        "BEAM supports at most 255 arguments; `arity = {explicit}` cannot be registered"
                    ),
                ));
            }
            Some(explicit) if explicit != inferred_arity => {
                return Err(syn::Error::new_spanned(
                    &user_fn.sig,
                    format!(
                        "explicit `arity = {explicit}` does not match inferred BEAM arity \
                         {inferred_arity} (reentrant #[bif(typed)] excludes the leading \
                         `&mut {}<'_>` context parameter)",
                        schedule.ctx_type_name(),
                    ),
                ));
            }
            Some(explicit) => explicit,
            None => inferred_arity,
        },
        CallbackShape::V2Stateless | CallbackShape::V2Env => {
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
    // The authored function keeps its name and signature, so Rust code and
    // unit tests call it directly; the shim beside it adapts BEAM calls.
    let orig_name = &user_fn.sig.ident;
    let shim_name = format_ident!("{}_shim", orig_name);
    let (shim_fn, func_expr, reentrant_expr, wants_process_lit, reentrant_schedule) = match shape {
        CallbackShape::V2Stateless => (
            build_v2_stateless_shim_fn(&shim_name, orig_name, arity, paths),
            quote!(#shim_name),
            quote!(::core::option::Option::None),
            args.wants_process.unwrap_or(false),
            None,
        ),
        CallbackShape::V2Env => (
            build_v2_env_shim_fn(&shim_name, orig_name, arity, paths),
            quote!(#shim_name),
            quote!(::core::option::Option::None),
            args.wants_process.unwrap_or(false),
            None,
        ),
        CallbackShape::Typed {
            leading_ctx,
            schedule,
            ..
        } => (
            build_typed_shim_fn(
                &user_fn,
                &shim_name,
                orig_name,
                arity,
                leading_ctx,
                schedule,
                paths,
            ),
            quote!(#shim_name),
            quote!(::core::option::Option::None),
            args.wants_process.unwrap_or(false) || schedule != TypedSchedule::Normal,
            None,
        ),
        CallbackShape::Reentrant { schedule, .. } => {
            let start_name = format_ident!("__dreamvm_reentrant_start_{}", orig_name);
            let reentrant = &paths.reentrant;
            let schedule_expr = match schedule {
                ReentrantSchedule::Async => quote!(#bif :: ReentrantBifSchedule::Async),
                ReentrantSchedule::Fiber => quote!(#bif :: ReentrantBifSchedule::Fiber),
                ReentrantSchedule::Thread => quote!(#bif :: ReentrantBifSchedule::Thread),
            };
            let error_info_str = args.error_info.as_ref().map(|(_, s)| s.as_str());
            let error_info_expr = match error_info_str {
                Some(mod_name) => quote!(::core::option::Option::Some(#mod_name)),
                None => quote!(::core::option::Option::None),
            };
            let start_fn = build_reentrant_start_fn(
                &user_fn,
                &start_name,
                orig_name,
                arity,
                schedule,
                error_info_str,
                paths,
            );
            (
                TokenStream2::new(),
                quote!(#reentrant :: unreachable_reentrant_bif_stub),
                quote! {
                    ::core::option::Option::Some(#bif :: ReentrantBifEntry {
                        schedule: #schedule_expr,
                        start: {
                            #start_fn
                            #start_name
                        },
                        error_info_module: #error_info_expr,
                        dev_entry_id: 0u64,
                    })
                },
                true,
                Some(schedule),
            )
        }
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
        pub const #bif_const: #bif :: BifDeclaration =
            #bif :: BifDeclaration {
                module: #module_str,
                function: #bif_name_str,
                arity: #arity_val,
                native_impl: env!("CARGO_PKG_NAME"),
            };
    };

    let declaration_submit = quote! {
        #inventory :: submit! {
            #bif :: BifDeclaration {
                module: #module_str,
                function: #bif_name_str,
                arity: #arity_val,
                native_impl: env!("CARGO_PKG_NAME"),
            }
        }
    };

    let capability_token = match &args.capability {
        Some((_, tag)) => quote! { ::core::option::Option::Some(#tag) },
        None => quote! { ::core::option::Option::None },
    };
    let is_public_lit = matches!(args.visibility, Visibility::Public);
    let inventory_submit = quote! {
        #inventory :: submit! {
            #bif :: CoreBifRegistration {
                module: #module_str,
                function: #bif_name_str,
                arity: #arity_val,
                base_cost: 1u32,
                capability: #capability_token,
                is_public: #is_public_lit,
                wants_process: #wants_process_lit,
                func: #func_expr,
                reentrant: #reentrant_expr,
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

    let dev_reentrant_submit = match reentrant_schedule {
        Some(schedule) => build_dev_reentrant_submit(
            &user_fn,
            orig_name,
            &module_str,
            bif_name_str,
            arity_val,
            is_public_lit,
            schedule,
            args.error_info.as_ref().map(|(_, s)| s.as_str()),
            paths,
        ),
        None => TokenStream2::new(),
    };

    Ok(quote! {
        #user_fn
        #shim_fn
        #metadata
        #declaration_submit
        #inventory_submit
        #dev_reload_marker
        #dev_reentrant_submit
    })
}

fn build_v2_stateless_shim_fn(
    shim_name: &Ident,
    user_fn_name: &Ident,
    arity: u32,
    paths: &RuntimePaths,
) -> TokenStream2 {
    let bif = &paths.bif;
    quote! {
        /// Direct v2 stateless-BIF shim generated by `#[bif]`.
        #[doc(hidden)]
        pub fn #shim_name<'ctx, 'call, 'vm>(
            __env: &mut #bif :: CoreBifEnv<'ctx, 'call, 'vm>,
            __args: &[#bif :: BifVal<'call>],
        ) -> #bif :: BifRet<'call> {
            debug_assert_eq!(
                __args.len(),
                #arity as usize,
                "v2 BIF {} called with wrong argument count",
                stringify!(#shim_name),
            );
            #user_fn_name(__env.ctx, __args)
        }
    }
}

fn build_v2_env_shim_fn(
    shim_name: &Ident,
    user_fn_name: &Ident,
    arity: u32,
    paths: &RuntimePaths,
) -> TokenStream2 {
    let bif = &paths.bif;
    quote! {
        /// Direct v2 `CoreBifEnv` shim generated by `#[bif]`.
        #[doc(hidden)]
        pub fn #shim_name<'ctx, 'call, 'vm>(
            __env: &mut #bif :: CoreBifEnv<'ctx, 'call, 'vm>,
            __args: &[#bif :: BifVal<'call>],
        ) -> #bif :: BifRet<'call> {
            debug_assert_eq!(
                __args.len(),
                #arity as usize,
                "v2 env BIF {} called with wrong argument count",
                stringify!(#shim_name),
            );
            #user_fn_name(__env, __args)
        }
    }
}

fn classify_typed_callback(
    user_fn: &ItemFn,
    schedule: Option<&(Lit, ParsedSchedule)>,
) -> syn::Result<CallbackShape> {
    let is_async = user_fn.sig.asyncness.is_some();
    let schedule = match (is_async, schedule) {
        (true, None | Some((_, ParsedSchedule::Reentrant(ReentrantSchedule::Async)))) => {
            return classify_reentrant_callback(user_fn, ReentrantSchedule::Async);
        }
        (true, Some((lit, other))) => {
            return Err(syn::Error::new_spanned(
                lit,
                format!(
                    "`async fn` reentrant #[bif(typed)] cannot use `schedule = {:?}`; \
                     omit `schedule` or use `schedule = \"async\"`, or drop `async` for \
                     synchronous schedules",
                    other.as_str(),
                ),
            ));
        }
        (false, Some((lit, ParsedSchedule::Reentrant(ReentrantSchedule::Async)))) => {
            return Err(syn::Error::new_spanned(
                lit,
                "`schedule = \"async\"` requires an `async fn`; change `fn` to `async fn` \
                 or choose `schedule = \"fiber\"` / `schedule = \"thread\"`",
            ));
        }
        (false, Some((_, ParsedSchedule::Reentrant(rsched)))) => {
            return classify_reentrant_callback(user_fn, *rsched);
        }
        (false, None) => TypedSchedule::Normal,
        (false, Some((_, ParsedSchedule::Typed(tsched)))) => *tsched,
    };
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
        schedule,
        inferred_arity,
    })
}

fn classify_reentrant_callback(
    user_fn: &ItemFn,
    schedule: ReentrantSchedule,
) -> syn::Result<CallbackShape> {
    let ctx_name = schedule.ctx_type_name();
    if let Some(abi) = &user_fn.sig.abi {
        let is_rust = abi.name.as_ref().is_some_and(|n| n.value() == "Rust");
        if !is_rust {
            return Err(syn::Error::new_spanned(
                abi,
                "reentrant #[bif(typed)] callbacks must use the default Rust ABI so panics can \
                 be caught instead of aborting across `extern` boundaries",
            ));
        }
    }
    if !user_fn.sig.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &user_fn.sig.generics,
            format!(
                "reentrant #[bif(typed)] callbacks cannot declare generic type, lifetime, \
                 or const parameters; use concrete owned argument types and an elided context \
                 lifetime (`&mut {ctx_name}<'_>`)"
            ),
        ));
    }
    if let Some(where_clause) = &user_fn.sig.generics.where_clause {
        return Err(syn::Error::new_spanned(
            where_clause,
            "reentrant #[bif(typed)] callbacks cannot declare a `where` clause; \
             use a concrete monomorphic signature",
        ));
    }
    if user_fn.sig.inputs.is_empty() {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            format!(
                "reentrant #[bif(typed)] callback is missing its context parameter; \
                 the first parameter must be `&mut {ctx_name}<'_>`"
            ),
        ));
    }
    for (idx, input) in user_fn.sig.inputs.iter().enumerate() {
        let FnArg::Typed(pat_ty) = input else {
            return Err(syn::Error::new_spanned(
                input,
                "reentrant #[bif(typed)] callbacks cannot take a `self` receiver; \
                 define a free function taking the context as its first parameter",
            ));
        };
        if type_contains_impl_trait(&pat_ty.ty) {
            let msg = if idx == 0 {
                format!(
                    "reentrant #[bif(typed)] context parameter cannot use `impl Trait`; \
                     use `&mut {ctx_name}<'_>`"
                )
            } else {
                "reentrant #[bif(typed)] value parameters cannot use `impl Trait`; \
                 use a concrete owned `BeamDecode + Send + 'static` type"
                    .to_owned()
            };
            return Err(syn::Error::new_spanned(&pat_ty.ty, msg));
        }
        if idx > 0 && type_contains_borrowed_str_or_bytes(&pat_ty.ty) {
            return Err(syn::Error::new_spanned(
                &pat_ty.ty,
                "reentrant #[bif(typed)] callbacks cannot borrow `&str` or `&[u8]` from the \
                 caller's heap; use `String` or `dreamvm::codec::Bytes` instead",
            ));
        }
    }
    // Parameter 0 is verified at type-check time (not syntactically) so type
    // aliases for `BifAsyncCtx` / `BifFiberCtx` / `BifThreadCtx` work cleanly.
    let value_count = user_fn.sig.inputs.len() - 1;
    let inferred_arity = u32::try_from(value_count).map_err(|_| {
        syn::Error::new_spanned(
            &user_fn.sig,
            "reentrant #[bif(typed)] supports at most 255 arguments",
        )
    })?;
    if inferred_arity > 255 {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            format!(
                "BEAM supports at most 255 arguments; inferred arity {inferred_arity} \
                 cannot be registered"
            ),
        ));
    }
    Ok(CallbackShape::Reentrant {
        schedule,
        inferred_arity,
    })
}

fn type_contains_impl_trait(ty: &Type) -> bool {
    match ty {
        Type::ImplTrait(_) => true,
        Type::Reference(r) => type_contains_impl_trait(&r.elem),
        Type::Ptr(p) => type_contains_impl_trait(&p.elem),
        Type::Tuple(tup) => tup.elems.iter().any(type_contains_impl_trait),
        Type::Array(arr) => type_contains_impl_trait(&arr.elem),
        Type::Slice(sl) => type_contains_impl_trait(&sl.elem),
        Type::Paren(p) => type_contains_impl_trait(&p.elem),
        Type::Group(g) => type_contains_impl_trait(&g.elem),
        Type::Path(p) => {
            p.qself
                .as_ref()
                .is_some_and(|qs| type_contains_impl_trait(&qs.ty))
                || p.path.segments.iter().any(|seg| match &seg.arguments {
                    syn::PathArguments::AngleBracketed(ab) => ab.args.iter().any(|arg| match arg {
                        syn::GenericArgument::Type(inner) => type_contains_impl_trait(inner),
                        syn::GenericArgument::AssocType(assoc) => {
                            type_contains_impl_trait(&assoc.ty)
                        }
                        _ => false,
                    }),
                    syn::PathArguments::Parenthesized(par) => {
                        par.inputs.iter().any(type_contains_impl_trait)
                            || matches!(
                                &par.output,
                                ReturnType::Type(_, out) if type_contains_impl_trait(out)
                            )
                    }
                    syn::PathArguments::None => false,
                })
        }
        _ => false,
    }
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
    user_fn_name: &Ident,
    arity: u32,
    leading_ctx: Option<TypedLeadingCtx>,
    schedule: TypedSchedule,
    paths: &RuntimePaths,
) -> TokenStream2 {
    let bif = &paths.bif;
    let nif = &paths.nif;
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
            TypedSchedule::DirtyCpu => quote!(#nif :: typed_bif::TypedDirtySchedule::Cpu),
            TypedSchedule::DirtyIo => quote!(#nif :: typed_bif::TypedDirtySchedule::Io),
            TypedSchedule::Normal => unreachable!(),
        };
        let mut decodes = Vec::with_capacity(beam_params.len());
        let mut call_args = Vec::with_capacity(beam_params.len());
        for (idx, param) in beam_params.iter().enumerate() {
            let ident = format_ident!("__arg_{idx}", span = Span::mixed_site());
            let ty = &param.ty;
            decodes.push(quote! {
                let #ident: #ty = match #nif :: typed_bif::decode_dirty_slab_arg::<#ty>(
                    &__slabs[#idx],
                    __atoms,
                    __resources,
                ) {
                    ::core::result::Result::Ok(__v) => __v,
                    ::core::result::Result::Err(__e) => {
                        return #nif :: typed_bif::DirtyTypedOutcome::Err(__e);
                    }
                };
            });
            call_args.push(ident);
        }
        return quote! {
            /// Dirty `SPACE_DETACHED` typed-BIF shim generated by `#[bif(typed)]`.
            #[doc(hidden)]
            pub fn #shim_name<'ctx, 'call, 'vm>(
                __env: &mut #bif :: CoreBifEnv<'ctx, 'call, 'vm>,
                __args: &[#bif :: BifVal<'call>],
            ) -> #bif :: BifRet<'call> {
                static __CALLSITE_ID: ::std::sync::OnceLock<u64> = ::std::sync::OnceLock::new();
                let __cid = *__CALLSITE_ID.get_or_init(|| {
                    #nif :: typed_bif::register_dirty_callsite(
                        #sched_variant,
                        #arity_usize,
                        |__slabs, __atoms, __resources| {
                            use #nif :: typed_bif::{
                                TypedDirtyEncodeReturn as _, TypedDirtySpecialReturn as _,
                            };
                            #(#decodes)*
                            let __out = #user_fn_name(#(#call_args),*);
                            let __wrap = #nif :: typed_bif::TypedBifOut::new(__out);
                            (&__wrap).lower_dirty_outcome(__atoms, __resources)
                        },
                    )
                });
                #nif :: typed_bif::run_typed_dirty_bif(__env, __args, __cid)
            }
        };
    }

    let mut decodes = Vec::with_capacity(beam_params.len());
    let mut call_args = Vec::with_capacity(beam_params.len());
    for (idx, param) in beam_params.iter().enumerate() {
        let ident = format_ident!("__arg_{idx}");
        let ty = elide_anonymous_ref_lifetimes(&param.ty);
        decodes.push(quote! {
            let #ident: #ty = match #nif :: typed_bif::decode_typed_bif_arg(
                &__dec,
                __args[#idx],
            ) {
                ::core::result::Result::Ok(__v) => __v,
                ::core::result::Result::Err(__e) => return #bif :: BifRet::err(__e),
            };
        });
        call_args.push(ident);
    }

    let body = match leading_ctx {
        None => {
            if beam_params.is_empty() {
                quote! {
                    let __out = #user_fn_name();
                }
            } else {
                quote! {
                    let __scratch = #nif :: core_codec::TurnByteScratch::new();
                    let __node_ctx = #nif :: typed_bif::TypedBifNodeCtx::from_atoms(__env.atoms);
                    let __out = {
                        let __read = __env.turn_read();
                        let __dec = #nif :: typed_bif::make_typed_bif_decoder(
                            &__read,
                            __env.atoms,
                            __env.resources,
                            &__scratch,
                            &__node_ctx,
                        );
                        #(#decodes)*
                        #user_fn_name(#(#call_args),*)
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
                    let __out = #user_fn_name(#ctx_arg);
                }
            } else {
                quote! {
                    let __scratch = #nif :: core_codec::TurnByteScratch::new();
                    let __node_ctx = #nif :: typed_bif::TypedBifNodeCtx::from_atoms(__env.atoms);
                    let (#(#call_args,)*) = {
                        let __read = __env.turn_read();
                        let __dec = #nif :: typed_bif::make_typed_bif_decoder(
                            &__read,
                            __env.atoms,
                            __env.resources,
                            &__scratch,
                            &__node_ctx,
                        );
                        #(#decodes)*
                        (#(#call_args,)*)
                    };
                    let __out = #user_fn_name(#ctx_arg, #(#call_args),*);
                }
            }
        }
    };

    quote! {
        /// Direct zero-alloc typed-BIF shim generated by `#[bif(typed)]`.
        #[doc(hidden)]
        pub fn #shim_name<'ctx, 'call, 'vm>(
            __env: &mut #bif :: CoreBifEnv<'ctx, 'call, 'vm>,
            __args: &[#bif :: BifVal<'call>],
        ) -> #bif :: BifRet<'call> {
            use #nif :: typed_bif::{
                TypedBifEncodeReturn as _, TypedBifSpecialReturn as _,
            };
            if __args.len() != #arity_usize {
                return #bif :: BifRet::err(#bif :: BifErr::BadArity);
            }
            #body
            let __wrap = #nif :: typed_bif::TypedBifOut::new(__out);
            (&__wrap).lower_typed_bif_ret(__env)
        }
    }
}

fn build_reentrant_start_fn(
    user_fn: &ItemFn,
    start_name: &Ident,
    user_fn_name: &Ident,
    arity: u32,
    schedule: ReentrantSchedule,
    error_info: Option<&str>,
    paths: &RuntimePaths,
) -> TokenStream2 {
    let bif = &paths.bif;
    let nif = &paths.nif;
    let word = &paths.word;
    let reentrant = &paths.reentrant;
    let arity_usize = arity as usize;

    let mut inputs = user_fn.sig.inputs.iter().filter_map(|arg| match arg {
        FnArg::Typed(pt) => Some(pt),
        FnArg::Receiver(_) => None,
    });
    let ctx_param_ty = &inputs
        .next()
        .expect("reentrant callback validated to have a context parameter")
        .ty;
    let value_params: Vec<&syn::PatType> = inputs.collect();

    let ctx_path = match schedule {
        ReentrantSchedule::Async => quote!(#reentrant :: BifAsyncCtx),
        ReentrantSchedule::Fiber => quote!(#reentrant :: BifFiberCtx),
        ReentrantSchedule::Thread => quote!(#reentrant :: BifThreadCtx),
    };
    let error_info_expr = match error_info {
        Some(mod_name) => quote!(::core::option::Option::Some(#mod_name)),
        None => quote!(::core::option::Option::None),
    };

    let arity_check = if arity_usize == 0 {
        quote! {
            if !__args.is_empty() {
                return ::core::result::Result::Err(
                    #bif :: ReentrantStartErr::Fast(#bif :: BifErr::BadArg),
                );
            }
        }
    } else {
        quote! {
            if __args.len() != #arity_usize {
                return ::core::result::Result::Err(
                    #bif :: ReentrantStartErr::Fast(#bif :: BifErr::BadArg),
                );
            }
        }
    };

    let mut call_args = Vec::with_capacity(value_params.len());
    let decode_section = if value_params.is_empty() {
        TokenStream2::new()
    } else {
        let mut slot_decls = Vec::with_capacity(value_params.len());
        let mut arg_asserts = Vec::with_capacity(value_params.len());
        let mut decode_steps = Vec::with_capacity(value_params.len());
        let mut unwraps = Vec::with_capacity(value_params.len());
        for (idx, param) in value_params.iter().enumerate() {
            let ident = format_ident!("__arg_{idx}", span = Span::mixed_site());
            let ty = &param.ty;
            slot_decls.push(quote! {
                let mut #ident: ::core::option::Option<#ty> = ::core::option::Option::None;
            });
            arg_asserts.push(quote! {
                __dreamvm_assert_reentrant_arg(&#ident);
            });
            decode_steps.push(quote! {
                match #reentrant :: decode_reentrant_arg_caught(&__dec, __args[#idx]) {
                    ::core::result::Result::Ok(__val) => {
                        #ident = ::core::option::Option::Some(__val);
                    }
                    ::core::result::Result::Err(__err) => {
                        break '__dreamvm_decode ::core::result::Result::Err(__err);
                    }
                }
            });
            unwraps.push(quote! {
                let ::core::option::Option::Some(#ident) = #ident else {
                    return ::core::result::Result::Err(
                        #bif :: ReentrantStartErr::Fast(#bif :: BifErr::BadArg),
                    );
                };
            });
            call_args.push(ident);
        }
        // Only slots before the final argument can hold `Some` when decode breaks with `Err`.
        let reverse_drops: Vec<TokenStream2> = call_args[..call_args.len() - 1]
            .iter()
            .rev()
            .map(|ident| {
                quote! {
                    #reentrant :: drop_reentrant_arg_caught(&mut #ident);
                }
            })
            .collect();
        quote! {
            #[inline(always)]
            fn __dreamvm_assert_reentrant_arg<__T>(_: &::core::option::Option<__T>)
            where
                __T: for<'__dreamvm_de> #nif :: core_codec::BeamDecode<'__dreamvm_de>
                    + ::core::marker::Send
                    + 'static,
            {
            }
            #(#slot_decls)*
            #(#arg_asserts)*
            let __decode_res: ::core::result::Result<(), #bif :: ReentrantStartErr> =
                '__dreamvm_decode: {
                    let __scratch = #nif :: core_codec::TurnByteScratch::new();
                    let __node_ctx = #nif :: typed_bif::TypedBifNodeCtx::from_atoms(__env.atoms);
                    let __read = __env.turn_read();
                    let __dec = #nif :: typed_bif::make_typed_bif_decoder(
                        &__read,
                        __env.atoms,
                        __env.resources,
                        &__scratch,
                        &__node_ctx,
                    );
                    #(#decode_steps)*
                    ::core::result::Result::Ok(())
                };
            if let ::core::result::Result::Err(__err) = __decode_res {
                #(#reverse_drops)*
                return ::core::result::Result::Err(__err);
            }
            #(#unwraps)*
        }
    };

    let lower_ret = quote! {
        #[allow(unused_imports)]
        use #reentrant :: {
            ReentrantLowerCallError as _, ReentrantLowerEncode as _,
            ReentrantLowerRaiseError as _,
        };
        let __wrap = #nif :: typed_bif::TypedBifOut::new(__ret);
        #[allow(clippy::needless_borrow)]
        (&&__wrap).lower_reentrant_bif_ret(
            &__atoms,
            &__resources,
            #error_info_expr,
        )
    };

    let start_ident = Ident::new("__start", Span::mixed_site());
    let atoms_ident = Ident::new("__atoms", Span::mixed_site());
    let resources_ident = Ident::new("__resources", Span::mixed_site());
    let brand_ident = Ident::new("__brand", Span::mixed_site());
    let cx_ident = Ident::new("__cx", Span::mixed_site());
    let prepared_expr = match schedule {
        ReentrantSchedule::Async => quote! {
            #reentrant :: box_async_task(move |#start_ident: #reentrant :: AsyncBifStartArgs| {
                ::std::boxed::Box::pin(async move {
                    let #atoms_ident = #start_ident.atoms();
                    let #resources_ident = #start_ident.resources();
                    let __ret = {
                        let mut #brand_ident = ();
                        let mut #cx_ident = #reentrant :: BifAsyncCtx::new_branded(#start_ident, &mut #brand_ident);
                        #user_fn_name(&mut #cx_ident #(, #call_args)*).await
                    };
                    let __atoms = #atoms_ident;
                    let __resources = #resources_ident;
                    #lower_ret
                })
            })
        },
        ReentrantSchedule::Fiber => quote! {
            #reentrant :: box_fiber_task(move |#start_ident: #reentrant :: FiberBifStartArgs<'_>| {
                let #atoms_ident = #start_ident.atoms();
                let #resources_ident = #start_ident.resources();
                let __ret = {
                    let mut #brand_ident = ();
                    let mut #cx_ident = #reentrant :: BifFiberCtx::new_branded(#start_ident, &mut #brand_ident);
                    #user_fn_name(&mut #cx_ident #(, #call_args)*)
                };
                let __atoms = #atoms_ident;
                let __resources = #resources_ident;
                #lower_ret
            })
        },
        ReentrantSchedule::Thread => quote! {
            #reentrant :: box_thread_task(move |#start_ident: #reentrant :: ThreadBifStartArgs| {
                let #atoms_ident = #start_ident.atoms();
                let #resources_ident = #start_ident.resources();
                let __ret = {
                    let mut #brand_ident = ();
                    let mut #cx_ident = #reentrant :: BifThreadCtx::new_branded(#start_ident, &mut #brand_ident);
                    #user_fn_name(&mut #cx_ident #(, #call_args)*)
                };
                let __atoms = #atoms_ident;
                let __resources = #resources_ident;
                #lower_ret
            })
        },
    };

    quote! {
        /// Reentrant typed-BIF one-shot start trampoline generated by `#[bif(typed)]`.
        #[doc(hidden)]
        #[allow(
            clippy::items_after_statements,
            clippy::let_unit_value,
            clippy::needless_borrow,
            clippy::needless_lifetimes,
            clippy::used_underscore_binding,
            elided_lifetimes_in_paths,
            non_snake_case,
            unused_imports,
            unused_mut,
            unused_variables
        )]
        fn #start_name<'ctx, 'call, 'vm>(
            __env: &mut #bif :: CoreBifEnv<'ctx, 'call, 'vm>,
            __args: &[#bif :: BifVal<'call>],
            _caller_pid: #word :: RawWord,
            _dylib_gen: u32,
            _dev_entry_id: u64,
        ) -> ::core::result::Result<#bif :: PreparedReentrantBox, #bif :: ReentrantStartErr> {
            // Exact non-coercing context type check (rejects `&Bif*Ctx<'_>` shared refs
            // and mismatched context types while accepting type aliases).
            #[inline(always)]
            fn __dreamvm_assert_reentrant_ctx<'__a, '__inv>(
                _: ::core::marker::PhantomData<&'__a mut #ctx_path<'__inv>>,
            ) where
                '__inv: '__a,
            {
            }
            __dreamvm_assert_reentrant_ctx(::core::marker::PhantomData::<#ctx_param_ty>);
            #arity_check
            #decode_section
            ::core::result::Result::Ok(#prepared_expr)
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_dev_reentrant_submit(
    user_fn: &ItemFn,
    user_fn_name: &Ident,
    module_str: &TokenStream2,
    bif_name_str: &str,
    arity: u32,
    is_public_lit: bool,
    schedule: ReentrantSchedule,
    error_info: Option<&str>,
    paths: &RuntimePaths,
) -> TokenStream2 {
    let bif = &paths.bif;
    let nif = &paths.nif;
    let inventory = &paths.inventory;
    let reentrant = &paths.reentrant;
    let arity_usize = arity as usize;

    let value_params: Vec<&syn::PatType> = user_fn
        .sig
        .inputs
        .iter()
        .filter_map(|arg| match arg {
            FnArg::Typed(pt) => Some(pt),
            FnArg::Receiver(_) => None,
        })
        .skip(1)
        .collect();

    let error_info_expr = match error_info {
        Some(mod_name) => quote!(::core::option::Option::Some(#mod_name)),
        None => quote!(::core::option::Option::None),
    };

    let (entry_trait, entry_out_ty, make_reg_fn) = match schedule {
        ReentrantSchedule::Async => (
            quote!(#reentrant :: dev_leaf::DevLeafAsyncEntry),
            quote!(#reentrant :: dev_leaf::DevLeafAsyncFactory),
            quote!(#reentrant :: dev_leaf::make_async_reg),
        ),
        ReentrantSchedule::Fiber => (
            quote!(#reentrant :: dev_leaf::DevLeafFiberEntry),
            quote!(#reentrant :: dev_leaf::DevLeafFiberFn),
            quote!(#reentrant :: dev_leaf::make_fiber_reg),
        ),
        ReentrantSchedule::Thread => (
            quote!(#reentrant :: dev_leaf::DevLeafThreadEntry),
            quote!(#reentrant :: dev_leaf::DevLeafThreadFn),
            quote!(#reentrant :: dev_leaf::make_thread_reg),
        ),
    };

    let mut call_args = Vec::with_capacity(value_params.len());
    let decode_section = if value_params.is_empty() {
        quote!(let _ = __dec;)
    } else {
        let mut slot_decls = Vec::with_capacity(value_params.len());
        let mut arg_asserts = Vec::with_capacity(value_params.len());
        let mut decode_steps = Vec::with_capacity(value_params.len());
        let mut unwraps = Vec::with_capacity(value_params.len());
        for (idx, param) in value_params.iter().enumerate() {
            let ident = format_ident!("__arg_{idx}", span = Span::mixed_site());
            let ty = &param.ty;
            slot_decls.push(quote! {
                let mut #ident: ::core::option::Option<#ty> = ::core::option::Option::None;
            });
            arg_asserts.push(quote! {
                __dreamvm_assert_reentrant_arg(&#ident);
            });
            decode_steps.push(quote! {
                match __dec.decode_arg(#idx) {
                    ::core::result::Result::Ok(__val) => {
                        #ident = ::core::option::Option::Some(__val);
                    }
                    ::core::result::Result::Err(__err) => {
                        break '__dreamvm_decode ::core::result::Result::Err(__err);
                    }
                }
            });
            unwraps.push(quote! {
                let ::core::option::Option::Some(#ident) = #ident else {
                    return ::core::result::Result::Err(
                        #bif :: ReentrantStartErr::Fast(#bif :: BifErr::BadArg),
                    );
                };
            });
            call_args.push(ident);
        }
        let reverse_drops: Vec<TokenStream2> = call_args[..call_args.len() - 1]
            .iter()
            .rev()
            .map(|ident| {
                quote! {
                    #reentrant :: drop_reentrant_arg_caught(&mut #ident);
                }
            })
            .collect();
        quote! {
            #[inline(always)]
            fn __dreamvm_assert_reentrant_arg<__T>(_: &::core::option::Option<__T>)
            where
                __T: for<'__dreamvm_de> #nif :: core_codec::BeamDecode<'__dreamvm_de>
                    + ::core::marker::Send
                    + 'static,
            {
            }
            #(#slot_decls)*
            #(#arg_asserts)*
            let __decode_res: ::core::result::Result<(), #bif :: ReentrantStartErr> =
                '__dreamvm_decode: {
                    #(#decode_steps)*
                    ::core::result::Result::Ok(())
                };
            if let ::core::result::Result::Err(__err) = __decode_res {
                #(#reverse_drops)*
                return ::core::result::Result::Err(__err);
            }
            #(#unwraps)*
        }
    };

    let lower_ret = quote! {
        #reentrant :: dev_leaf::dev_leaf_lower_outcome(move |__atoms, __resources| {
            #[allow(unused_imports)]
            use #reentrant :: {
                ReentrantLowerCallError as _, ReentrantLowerEncode as _,
                ReentrantLowerRaiseError as _,
            };
            let __wrap = #nif :: typed_bif::TypedBifOut::new(__ret);
            #[allow(clippy::needless_borrow)]
            (&&__wrap).lower_reentrant_bif_ret(
                __atoms,
                __resources,
                #error_info_expr,
            )
        })
    };

    let start_ident = Ident::new("__start", Span::mixed_site());
    let brand_ident = Ident::new("__brand", Span::mixed_site());
    let cx_ident = Ident::new("__cx", Span::mixed_site());
    let prepared_expr = match schedule {
        ReentrantSchedule::Async => quote! {
            #reentrant :: dev_leaf::box_dev_leaf_async(move |#start_ident: #reentrant :: dev_leaf::DevLeafAsyncStartArgs| {
                ::std::boxed::Box::pin(async move {
                    let __ret = {
                        let mut #brand_ident = ();
                        let mut #cx_ident = #reentrant :: BifAsyncCtx::new_dev_leaf_branded(
                            #start_ident,
                            &mut #brand_ident,
                        );
                        #user_fn_name(&mut #cx_ident #(, #call_args)*).await
                    };
                    #lower_ret
                })
            })
        },
        ReentrantSchedule::Fiber => quote! {
            #reentrant :: dev_leaf::box_dev_leaf_fiber(move |#start_ident: #reentrant :: dev_leaf::DevLeafFiberStartArgs<'_>| {
                let __ret = {
                    let mut #brand_ident = ();
                    let mut #cx_ident = #reentrant :: BifFiberCtx::new_dev_leaf_branded(
                        #start_ident,
                        &mut #brand_ident,
                    );
                    #user_fn_name(&mut #cx_ident #(, #call_args)*)
                };
                #lower_ret
            })
        },
        ReentrantSchedule::Thread => quote! {
            #reentrant :: dev_leaf::box_dev_leaf_thread(move |#start_ident: #reentrant :: dev_leaf::DevLeafThreadStartArgs| {
                let __ret = {
                    let mut #brand_ident = ();
                    let mut #cx_ident = #reentrant :: BifThreadCtx::new_dev_leaf_branded(
                        #start_ident,
                        &mut #brand_ident,
                    );
                    #user_fn_name(&mut #cx_ident #(, #call_args)*)
                };
                #lower_ret
            })
        },
    };

    quote! {
        #[allow(unexpected_cfgs)]
        const _: () = {
            #[cfg(all(
                unix,
                dreamvm_dev_reload,
                any(debug_assertions, dreamvm_force_dev_reload)
            ))]
            const _: () = {
                struct __DreamvmDevEntry;

                #[allow(
                    clippy::items_after_statements,
                    clippy::let_unit_value,
                    clippy::needless_borrow,
                    clippy::needless_lifetimes,
                    clippy::used_underscore_binding,
                    elided_lifetimes_in_paths,
                    non_snake_case,
                    unused_imports,
                    unused_mut,
                    unused_variables
                )]
                impl #entry_trait for __DreamvmDevEntry {
                    const ARITY: usize = #arity_usize;

                    fn start(
                        __dec: &#reentrant :: dev_leaf::DevLeafArgDecoder<'_>,
                    ) -> ::core::result::Result<#entry_out_ty, #bif :: ReentrantStartErr> {
                        #decode_section
                        ::core::result::Result::Ok(#prepared_expr)
                    }
                }

                fn __dreamvm_dev_build() -> #bif :: dev_abi::DevReentrantBifRegistration {
                    #make_reg_fn::<__DreamvmDevEntry>(#reentrant :: dev_leaf::DevLeafBifMeta {
                        module: #module_str,
                        function: #bif_name_str,
                        arity: #arity,
                        base_cost: 1u32,
                        is_public: #is_public_lit,
                        error_info_module: #error_info_expr,
                        native_impl: ::core::env!("CARGO_PKG_NAME"),
                        origin: ::core::module_path!(),
                    })
                }

                #inventory :: submit! {
                    #bif :: dev_abi::DevReentrantBifFactory {
                        build: __dreamvm_dev_build,
                    }
                }
            };
        };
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

    fn expand_with(attr: TokenStream2, item: ItemFn, paths: &RuntimePaths) -> String {
        expand_bif(attr, item, paths)
            .expect("v2 test declaration expands")
            .to_string()
    }

    fn expand(attr: TokenStream2, item: ItemFn) -> String {
        expand_with(attr, item, &resolved_runtime_paths())
    }

    fn synthetic_paths(bif: &str) -> RuntimePaths {
        let bif: TokenStream2 = bif.parse().expect("synthetic path parses");
        RuntimePaths {
            bif,
            nif: quote!(::kit_nif),
            word: quote!(::kit_word),
            inventory: quote!(::kit_inventory),
            reentrant: quote!(::kit_reentrant),
        }
    }

    #[test]
    fn generated_quotes_interpolate_resolved_runtime_paths() {
        let output = expand_with(
            quote! { module = "erlang", arity = 1 },
            syn::parse_quote! {
                fn probe<'call>(
                    _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                    args: &[::dreamvm_core_bif::BifVal<'call>],
                ) -> ::dreamvm_core_bif::BifRet<'call> {
                    ::dreamvm_core_bif::BifRet::ok(args[0])
                }
            },
            &synthetic_paths("::bif_kit"),
        );
        assert!(output.contains(":: bif_kit :: CoreBifEnv"), "got: {output}");
        assert!(
            output.contains(":: bif_kit :: CoreBifRegistration"),
            "got: {output}"
        );
        assert!(
            output.contains(":: bif_kit :: BifDeclaration"),
            "got: {output}"
        );
        assert!(
            output.contains(":: kit_inventory :: submit"),
            "got: {output}"
        );
        assert!(
            !output.contains(":: dreamvm_core_bif :: CoreBifRegistration")
                && !output.contains("PROBE_BIF : :: dreamvm_core_bif"),
            "generated references must use the resolved path: {output}"
        );
        // Authored callback tokens survive verbatim: the emitted inner fn
        // keeps a path the post-hoc rewriters used to redirect.
        assert!(
            output.contains(":: dreamvm_core_bif :: BifCtx"),
            "authored signature untouched: {output}"
        );
    }

    #[test]
    fn authored_callback_tokens_are_never_scanned() {
        let output = expand(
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
        );
        assert!(
            output.contains(":: tokio :: runtime :: Handle"),
            "authored body must survive verbatim: {output}"
        );
        assert!(
            output.contains("crate :: inventory :: lint_scanner"),
            "authored body must survive verbatim: {output}"
        );
        assert!(!output.contains("__private"), "got: {output}");
        assert!(
            output.contains("probe (__env . ctx , __args)"),
            "the shim still calls the authored inner fn: {output}"
        );
    }

    #[test]
    fn resolved_paths_follow_this_crate_dependency_graph() {
        let paths = resolved_runtime_paths();
        // This crate's dev-dependencies rename the direct runtime packages,
        // so the resolver emits their local identifiers.
        // The direct runtime dependency is aliased to the keyword `type`, so the
        // resolved path is a raw identifier.
        assert_eq!(paths.bif.to_string(), ":: r#type");
        assert_eq!(paths.inventory.to_string(), ":: inv");
        // `dreamvm-nif` is not a dev-dependency here, so the canonical path
        // stands and fails visibly if a typed BIF ever needs it.
        assert_eq!(paths.nif.to_string(), ":: dreamvm_nif");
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
            expanded.contains("const extern \"C\" fn probe <"),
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
            &synthetic_paths("::bif_kit"),
        )
        .expect_err("unsafe callbacks must be rejected");
        assert!(
            error.to_string().contains("cannot be `unsafe fn`"),
            "got: {error}"
        );
    }

    #[test]
    fn variadic_bif_callbacks_are_rejected_at_intake() {
        let mut user_fn: ItemFn = syn::parse_quote! {
            extern "C" fn probe<'call>(
                _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                _args: &[::dreamvm_core_bif::BifVal<'call>],
            ) -> ::dreamvm_core_bif::BifRet<'call> {
                unreachable!()
            }
        };
        let variadic_sig: syn::Signature = syn::parse_quote! {
            extern "C" fn probe<'call>(
                _ctx: &mut ::dreamvm_core_bif::BifCtx<'call>,
                _args: &[::dreamvm_core_bif::BifVal<'call>],
                ...
            ) -> ::dreamvm_core_bif::BifRet<'call>
        };
        user_fn.sig.variadic = variadic_sig.variadic;
        let error = expand_bif(
            quote! { module = "erlang", arity = 2 },
            user_fn,
            &synthetic_paths("::bif_kit"),
        )
        .expect_err("variadic callbacks must be rejected");
        assert!(
            error.to_string().contains("cannot be variadic"),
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
            &synthetic_paths("::bif_kit"),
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
            &synthetic_paths("::bif_kit"),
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
        assert!(stateless.contains(":: r#type :: CoreBifRegistration"));
        assert!(stateless.contains("v2_hd (__env . ctx , __args)"));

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
        assert!(env_aware.contains(":: r#type :: CoreBifRegistration"));
        assert!(env_aware.contains("wants_process : true"));
        assert!(env_aware.contains("v2_self (__env , __args)"));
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
            quote! { module = "erlang", arity = 1, error_info = "a", error_info = "b" },
            quote! {
                module = "erlang", arity = 1,
                visibility = "public", visibility = "private_nif"
            },
        ];
        for attr in repeated {
            let error = expand_bif(attr, sig.clone(), &synthetic_paths("::bif_kit"))
                .expect_err("repeated #[bif] option must be rejected");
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
            &synthetic_paths("::bif_kit"),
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
            &synthetic_paths("::bif_kit"),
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
            &synthetic_paths("::bif_kit"),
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
        assert!(ctx_typed.contains("make_adder (& mut * __env . ctx , __arg_0)"));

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
            &synthetic_paths("::bif_kit"),
        )
        .expect_err("dirty typed BIF must reject borrowed &str");
        assert!(
            borrowed_dirty
                .to_string()
                .contains("cannot borrow `&[u8]` or `&str`")
        );
        assert!(pure_typed.contains("reentrant : :: core :: option :: Option :: None"));
        assert!(ctx_typed.contains("reentrant : :: core :: option :: Option :: None"));
        assert!(dirty_typed.contains("reentrant : :: core :: option :: Option :: None"));
        assert!(!pure_typed.contains("__private :: reentrant"));
        assert!(!ctx_typed.contains("__private :: reentrant"));
        assert!(!dirty_typed.contains("__private :: reentrant"));
        assert!(!pure_typed.contains("reentrant_bif"));
        assert!(!ctx_typed.contains("reentrant_bif"));
        assert!(!dirty_typed.contains("reentrant_bif"));
    }

    #[test]
    fn reentrant_bif_expands_three_schedules_with_staged_decode() {
        let paths = synthetic_paths("::bif_kit");

        let async_out = expand_with(
            quote! {
                module = "pricing",
                name = "quote",
                arity = 2,
                visibility = "private_nif",
                error_info = "pricing_err",
                typed
            },
            syn::parse_quote! {
                pub async fn quote_async(
                    cx: &mut MyCx<'_>,
                    (a, b): (u64, u64),
                    label: String,
                ) -> u64 {
                    let _ = (cx, label);
                    a + b
                }
            },
            &paths,
        );
        assert!(async_out.contains("QUOTE_ASYNC_ARITY : u32 = 2u32"));
        assert!(async_out.contains("is_public : false"));
        assert!(async_out.contains("wants_process : true"));
        assert!(async_out.contains(":: kit_reentrant :: unreachable_reentrant_bif_stub"));
        assert!(async_out.contains(":: bif_kit :: ReentrantBifSchedule :: Async"));
        assert!(async_out.contains("dev_entry_id : 0u64"));
        assert!(
            async_out.contains(
                "error_info_module : :: core :: option :: Option :: Some (\"pricing_err\")"
            )
        );
        assert!(async_out.contains(":: kit_reentrant :: box_async_task"));
        assert!(async_out.contains(":: kit_reentrant :: BifAsyncCtx :: new_branded"));
        assert!(async_out.contains("quote_async (& mut __cx , __arg_0 , __arg_1) . await"));
        assert!(async_out.contains(":: kit_reentrant :: decode_reentrant_arg_caught"));
        assert!(
            async_out.contains(":: kit_reentrant :: drop_reentrant_arg_caught (& mut __arg_0)")
        );
        assert!(async_out.contains("lower_reentrant_bif_ret"));

        let async_explicit = expand_with(
            quote! { module = "pricing", typed, schedule = "async" },
            syn::parse_quote! {
                pub async fn ping(cx: &mut BifAsyncCtx<'_>) -> u64 {
                    let _ = cx;
                    1
                }
            },
            &paths,
        );
        assert!(async_explicit.contains("PING_ARITY : u32 = 0u32"));
        assert!(async_explicit.contains("! __args . is_empty ()"));
        assert!(async_explicit.contains("ping (& mut __cx) . await"));

        let fiber_out = expand_with(
            quote! { module = "pricing", typed, schedule = "fiber" },
            syn::parse_quote! {
                pub fn walk(cx: &mut BifFiberCtx<'_>, a: u64, b: String, c: Vec<u8>) -> u64 {
                    let _ = (cx, b, c);
                    a
                }
            },
            &paths,
        );
        assert!(fiber_out.contains(":: bif_kit :: ReentrantBifSchedule :: Fiber"));
        assert!(fiber_out.contains(":: kit_reentrant :: box_fiber_task"));
        assert!(fiber_out.contains(":: kit_reentrant :: BifFiberCtx :: new_branded"));
        let drop_1 = fiber_out
            .find("drop_reentrant_arg_caught (& mut __arg_1)")
            .expect("drops arg 1");
        let drop_0 = fiber_out
            .find("drop_reentrant_arg_caught (& mut __arg_0)")
            .expect("drops arg 0");
        assert!(
            drop_1 < drop_0,
            "prior decoded args must drop in reverse order"
        );
        assert!(!fiber_out.contains("drop_reentrant_arg_caught (& mut __arg_2)"));

        let thread_out = expand_with(
            quote! { module = "pricing", typed, schedule = "thread" },
            syn::parse_quote! {
                pub fn block(cx: &mut BifThreadCtx<'_>, input: String) -> u64 {
                    let _ = cx;
                    input.len() as u64
                }
            },
            &paths,
        );
        assert!(thread_out.contains(":: bif_kit :: ReentrantBifSchedule :: Thread"));
        assert!(thread_out.contains(":: kit_reentrant :: box_thread_task"));
        assert!(thread_out.contains(":: kit_reentrant :: BifThreadCtx :: new_branded"));
        assert!(thread_out.contains("error_info_module : :: core :: option :: Option :: None"));
    }

    #[test]
    fn reentrant_bif_rejects_invalid_combinations() {
        let paths = synthetic_paths("::bif_kit");

        let cases: Vec<(TokenStream2, ItemFn, &str)> = vec![
            (
                quote! { module = "m" },
                syn::parse_quote! { async fn f(cx: &mut BifAsyncCtx<'_>) -> u64 { 0 } },
                "reentrant #[bif] requires `typed`",
            ),
            (
                quote! { module = "m", schedule = "fiber" },
                syn::parse_quote! { fn f(cx: &mut BifFiberCtx<'_>) -> u64 { 0 } },
                "reentrant #[bif] requires `typed`",
            ),
            (
                quote! { module = "m", schedule = "thread" },
                syn::parse_quote! { fn f(cx: &mut BifThreadCtx<'_>) -> u64 { 0 } },
                "reentrant #[bif] requires `typed`",
            ),
            (
                quote! { module = "m", schedule = "async" },
                syn::parse_quote! { async fn f(cx: &mut BifAsyncCtx<'_>) -> u64 { 0 } },
                "reentrant #[bif] requires `typed`",
            ),
            (
                quote! { module = "m", typed, schedule = "fiber" },
                syn::parse_quote! { async fn f(cx: &mut BifAsyncCtx<'_>) -> u64 { 0 } },
                "cannot use `schedule = \"fiber\"`",
            ),
            (
                quote! { module = "m", typed, schedule = "dirty_io" },
                syn::parse_quote! { async fn f(cx: &mut BifAsyncCtx<'_>) -> u64 { 0 } },
                "cannot use `schedule = \"dirty_io\"`",
            ),
            (
                quote! { module = "m", typed, schedule = "normal" },
                syn::parse_quote! { async fn f(cx: &mut BifAsyncCtx<'_>) -> u64 { 0 } },
                "cannot use `schedule = \"normal\"`",
            ),
            (
                quote! { module = "m", typed, schedule = "async" },
                syn::parse_quote! { fn f(cx: &mut BifAsyncCtx<'_>) -> u64 { 0 } },
                "requires an `async fn`",
            ),
            (
                quote! { module = "m", typed },
                syn::parse_quote! { async unsafe fn f(cx: &mut BifAsyncCtx<'_>) -> u64 { 0 } },
                "cannot be `unsafe fn`",
            ),
            (
                quote! { module = "m", typed, schedule = "thread" },
                syn::parse_quote! { extern "C" fn f(cx: &mut BifThreadCtx<'_>) -> u64 { 0 } },
                "default Rust ABI",
            ),
            (
                quote! { module = "m", typed, schedule = "fiber" },
                syn::parse_quote! { extern "C" fn f(cx: &mut BifFiberCtx<'_>) -> u64 { 0 } },
                "default Rust ABI",
            ),
            (
                quote! { module = "m", typed },
                syn::parse_quote! { async fn f(&self, cx: &mut BifAsyncCtx<'_>) -> u64 { 0 } },
                "cannot take a `self` receiver",
            ),
            (
                quote! { module = "m", typed },
                syn::parse_quote! { async fn f<T>(cx: &mut BifAsyncCtx<'_>, x: T) -> u64 { 0 } },
                "cannot declare generic",
            ),
            (
                quote! { module = "m", typed },
                syn::parse_quote! { async fn f<'a>(cx: &mut BifAsyncCtx<'a>) -> u64 { 0 } },
                "cannot declare generic",
            ),
            (
                quote! { module = "m", typed },
                syn::parse_quote! { async fn f(cx: &mut BifAsyncCtx<'_>) -> u64 where u64: Send { 0 } },
                "cannot declare a `where` clause",
            ),
            (
                quote! { module = "m", typed },
                syn::parse_quote! { async fn f(cx: &mut BifAsyncCtx<'_>, x: impl Send) -> u64 { 0 } },
                "cannot use `impl Trait`",
            ),
            (
                quote! { module = "m", typed },
                syn::parse_quote! { async fn f() -> u64 { 0 } },
                "missing its context parameter",
            ),
            (
                quote! { module = "m", typed, capability = "net" },
                syn::parse_quote! { async fn f(cx: &mut BifAsyncCtx<'_>) -> u64 { 0 } },
                "SandboxPolicy::{allow_reentrant_bifs, allow_reentrant_thread_bifs}",
            ),
            (
                quote! { module = "m", typed, arity = 2 },
                syn::parse_quote! { async fn f(cx: &mut BifAsyncCtx<'_>, x: u64) -> u64 { x } },
                "excludes the leading `&mut BifAsyncCtx<'_>` context parameter",
            ),
            (
                quote! { module = "m", typed, arity = 256 },
                syn::parse_quote! { async fn f(cx: &mut BifAsyncCtx<'_>) -> u64 { 0 } },
                "at most 255",
            ),
            (
                quote! { module = "m", typed, error_info = "bad_mod" },
                syn::parse_quote! { fn f(x: u64) -> u64 { x } },
                "only supported on reentrant #[bif(typed)]",
            ),
            (
                quote! { module = "m", typed, wants_process = false },
                syn::parse_quote! { async fn f(cx: &mut BifAsyncCtx<'_>) -> u64 { 0 } },
                "wants_process = true",
            ),
        ];
        for (attr, item, expected) in cases {
            let err = expand_bif(attr, item, &paths)
                .expect_err("invalid reentrant declaration must fail");
            assert!(
                err.to_string().contains(expected),
                "expected error containing {expected:?}, got: {err}"
            );
        }
    }
}
