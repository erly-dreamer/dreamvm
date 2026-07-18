//! Declare Rust functions that the DREAM runtime can call as BEAM BIFs.
//!
//! `#[bif]` generates typed argument conversion, return encoding, reduction
//! accounting, dispatch wrappers, metadata, and inventory registration. The
//! annotated body remains ordinary Rust and owns the BIF's behavior.
//!
//! # Example
//!
//! ```text
//! use dreamvm_native::bif::bif;
//!
//! #[bif(module = "Elixir.Counter.Native", name = "add", arity = 2, cost = 1)]
//! fn add(left: u64, right: u64) -> u64 {
//!     left + right
//! }
//! ```
//!
//! Synchronous arguments use `Decode` for owned values and `DecodeRef` for
//! immutable borrows such as `&str` and `&[u8]`. Owned returns use `Encode`.
//! An omitted return type encodes Rust's unit value as the empty BEAM tuple
//! `{}`. Conversion failures become `error:badarg` before the body runs.
//!
//! Use `Term` to clone a raw argument, `&Term` to borrow one for the call, or
//! `Term` as the return type to bypass typed encoding.
//!
//! # Execution forms
//!
//! - A normal BIF has one Rust parameter per BEAM argument.
//! - `wants_env = true` prepends `&mut dyn EnvOps` for non-suspending effects.
//! - `wants_process = true` takes `&Pid`, the BEAM arguments, and a final
//!   concrete process-table borrow.
//! - `schedule = "dirty_cpu"` or `"dirty_io"` takes owned arguments plus a
//!   trailing `CancelToken`, and returns an owned `Encode` value or
//!   `Result<T, Exception>`.
//! - `Result<NativeOutcome, Exception>` is the full trapping or higher-order
//!   form.
//!
//! Environment-aware, process-aware, and dirty forms are mutually exclusive.
//! Dirty arguments must be owned because the body may cross a thread boundary.
//! An attributed dirty call always returns a cancellable trap before its body
//! runs. Tokio-backed schedulers use `spawn_blocking` for either runtime flavor;
//! a scheduler without a Tokio handle uses the VM's bounded standard-worker
//! fallback. Saturation raises `error:system_limit`; a direct call outside a
//! scheduler slot remains synchronous.
//!
//! # What this generates
//!
//! For a function named `add`, the macro introduces:
//!
//! - `add_inner`, the original body and signature;
//! - `add_cost`, which evaluates cost from raw `&Term` arguments;
//! - `add_bif`, the fast `-> Term` wrapper when that entry shape applies;
//! - `add_shim`, the `NativeOutcome` registry adapter;
//! - `ADD_MODULE`, `ADD_NAME`, `ADD_ARITY`, and the typed `ADD_BIF` descriptor;
//! - an `inventory::submit!` registration.
//!
//! A dynamic cost also generates `add_cost_slice`, which adapts the per-argument
//! cost function to the registry callback shape. All implementation items are
//! hidden from generated docs.
//!
//! Call `_inner` when BIFs in the same crate share an implementation. `_shim`
//! is reserved for registry dispatch; direct calls skip the fast wrapper's
//! reduction and panic handling. `cargo xtask check-shim-callers` enforces that
//! boundary.
//!
//! The fast wrapper is generated for non-trapping normal and process-aware
//! BIFs. Environment-aware, dirty, and full-outcome functions dispatch through
//! their shim because their context or result cannot fit `-> Term`.
//!
//! # Reductions and failures
//!
//! Fast wrappers compute and charge cost from the raw BEAM arguments before
//! decoding. Malformed arguments therefore still consume the declared cost,
//! and `len(argN)` observes the original term. Fast wrappers turn a caught
//! panic into `error:rust_panic`.
//!
//! Registry shims prepare arguments and normalize returns, but do not charge
//! reductions. The surrounding registry dispatch owns that part of the full
//! call path. Dirty shims additionally translate a worker panic into
//! `error:rust_panic` because it completes after registry dispatch returns.
//!
//! # Consumer dependencies
//!
//! Application crates should depend on `dreamvm-native`. The macro detects the
//! facade, including a renamed Cargo dependency, and rewrites generated runtime
//! paths through its hidden implementation reexports. First-party component
//! crates with a direct `dreamvm-bif-traits` dependency keep direct component
//! paths.
//!
//! The macro recognizes `Term`, `Result`, and `NativeOutcome` by their final
//! path segment because proc macros run before type resolution. Qualified paths
//! work; opaque aliases do not. See `docs/crates/dreamvm-bif-macro.md` for the
//! complete generated contract and current limitations.

extern crate proc_macro;

use proc_macro::TokenStream;
use proc_macro_crate::{FoundCrate, crate_name};
use proc_macro2::{Group, Span, TokenStream as TokenStream2, TokenTree};
use quote::{format_ident, quote};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::visit::Visit;
use syn::{
    Expr, ExprLit, FnArg, Ident, ItemFn, Lit, Meta, MetaNameValue, Pat, PatIdent, ReturnType,
    Token, Type, parse_macro_input,
};

mod cost;
mod module;

use cost::CostExpr;

/// The reduction cost a `#[bif]` charges when the site omits `cost = ...`.
///
/// One reduction -- the same baseline a trivial call step costs -- so an
/// un-calibrated BIF is charged as a single unit of work rather than free.
/// A cost-calibration overlay (a later increment) replaces this for entries
/// whose [`CostOrigin`](dreamvm_error) is `Default`; an explicit `cost =` at
/// the site opts out of both the default and the overlay.
const DEFAULT_BIF_COST: u32 = 1;

/// The crate-root const the statement form of `bif_module!` defines and a
/// module-less `#[bif]` defaults to. A one-module-per-crate convention (the
/// native twin of the Rustler shim's `__DREAM_RUSTLER_MODULE`): the name is
/// fixed so `#[bif]` bakes `module = crate::__BIF_MODULE` at its own expansion
/// without reading the sibling statement -- sidestepping proc-macro attribute
/// isolation the same way the shim does.
pub(crate) const NATIVE_BIF_MODULE_CONST: &str = "__BIF_MODULE";

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// The `#[bif]` attribute macro.
///
/// Annotates a Rust function to declare it as a BEAM BIF. The expansion
/// introduces the renamed body (`<name>_inner`), cost function, registry shim,
/// MFA metadata, inventory registration, and, where applicable, the
/// monomorphized fast wrapper `<name>_bif<P: SchedulingPolicy>`.
///
/// ## Required attributes
///
/// - `module = "<erlang-module>"` -- the BEAM module name (e.g. `"erlang"`).
///   The one field the macro cannot derive; a per-crate `bif_module!` block can
///   hoist it so each function omits it.
///
/// ## Derived attributes (optional overrides)
///
/// - `name = "<function-name>"` -- the BEAM function name. Defaults to the Rust
///   fn ident. Write it only when the BEAM name is not a valid ident (`"+"`,
///   `"!"`), is a CamelCase C-NIF name, or is arity-decorated.
/// - `arity = <N>` -- the BEAM arity. Derived from the signature (parameter
///   count minus the execution-form context params). When present it is
///   cross-checked against the derived value as an assertion.
/// - `cost = <expr>` -- reduction cost; integer, `u32` constant path, or DSL
///   string. Defaults to `1` when omitted. An explicit cost is authoritative
///   (a calibration overlay never touches it); a defaulted cost is eligible for
///   overlay. Pin it for the OTP-parity trap bounds; otherwise leave it.
///
/// ## Optional attributes
///
/// - `wants_env = true` -- prepend `&mut dyn EnvOps` for non-suspending VM
///   effects.
/// - `wants_process = true` -- use the lower component process/table form.
/// - `schedule = "dirty_cpu" | "dirty_io"` -- decode owned arguments and run
///   blocking work through the dirty scheduler contract.
/// - `charge_owner = "descriptor" | "body" | "continuation" | "intercept"`
///   -- record which component owns reduction accounting. Defaults to
///   `"descriptor"`; this is cold audit metadata and does not change dispatch.
/// - `capability = "<tag>"` -- gate the BIF on a VM construction-time
///   capability (ADR 0036); plain form only.
///
/// Synchronous arguments may be owned codec values, immutable codec borrows,
/// `Term`, or `&Term`. Owned returns are encoded automatically; `Term` remains
/// the raw return form. Dirty arguments and typed returns must be owned.
/// Conversion failures become `error:badarg`.
///
/// ## Consumer requirements
///
/// Application crates should depend on `dreamvm-native`; generated paths then
/// route through its hidden implementation facade, including the typed codec.
/// Lower component crates instead provide whichever component dependencies
/// their selected form names in the expansion. The compile-pass fixtures in
/// this crate pin those direct dependency requirements.
#[proc_macro_attribute]
pub fn bif(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr2 = TokenStream2::from(attr);
    let user_fn = parse_macro_input!(item as ItemFn);

    match expand_bif(attr2, user_fn) {
        Ok(ts) => rewrite_for_sdk_facade(ts).into(),
        Err(e) => e.to_compile_error().into(),
    }
}

/// Bind a BEAM `module` (and optionally an ADR 0036 `capability`) once for a
/// group of `#[bif]` functions.
///
/// `bif_module!` is a *pre-processor*, not a second BIF surface: it stamps the
/// header's `module` onto each contained `#[bif]` attribute that does not
/// already carry one, then re-emits the items for the ordinary `#[bif]`
/// attribute macro to expand. ADR 0003 keeps `#[bif]` as *the* canonical BIF
/// surface; this construct only removes the per-function repetition of the
/// module string. A function without a `#[bif]` attribute stays an ordinary
/// function -- the block never turns a bare `fn` into a BIF, so the BEAM
/// surface stays auditable at a glance.
///
/// ```ignore
/// bif_module! {
///     module: "Elixir.MyApp.Native",
///
///     #[bif]
///     fn noop() {}
///
///     #[bif(cost = "len(arg1) / 16 + 1")]
///     fn checksum(binary: &[u8]) -> u64 { /* ... */ }
/// }
/// ```
///
/// An explicit per-fn key overrides the header for that function, so a mixed-
/// module group writes the exception on the outlier (`#[bif(module = "...")]`)
/// and hoists the rest.
///
/// ## Statement form (one-module-per-crate)
///
/// For the common single-module crate, a name-only statement is terser and lets
/// the functions stay flat at top level -- character-identical to a Rustler
/// crate's `init!` + top-level `#[nif]`s:
///
/// ```ignore
/// bif_module!("prim_socket");
///
/// #[bif]
/// fn recv(sock: SockRef, len: usize) -> ... { /* ... */ }
/// ```
///
/// It emits a crate-root `const __BIF_MODULE`, and a `#[bif]` with no `module`
/// defaults to `module = crate::__BIF_MODULE`. They compose through the fixed
/// const name (a convention), not by the attribute reading the statement, so
/// each `#[bif]` bakes its own module at its own expansion.
#[proc_macro]
pub fn bif_module(item: TokenStream) -> TokenStream {
    // Statement form `bif_module!("mod");` opens with a string literal; the
    // block form `bif_module! { module: ..., <items> }` opens with the `module`
    // ident. Discriminate on the first token.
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

/// Route generated runtime paths through `dreamvm-native` when it is the
/// consumer's only DREAM dependency.
///
/// Internal BIF crates depend on `dreamvm-bif-traits` directly and retain the
/// original absolute paths. An application crate that depends only on the SDK
/// cannot name transitive crates from a proc-macro expansion, so the facade
/// reexports those implementation crates from its hidden `__private` module.
/// `proc-macro-crate` also preserves Cargo dependency renames such as
/// `sdk = { package = "dreamvm-native", ... }`.
fn rewrite_for_sdk_facade(stream: TokenStream2) -> TokenStream2 {
    if crate_name("dreamvm-bif-traits").is_ok() {
        return stream;
    }

    // Prefer the `dreamvm-native` SDK facade. Fall back to the `rustler`
    // compatibility shim: a Rustler NIF crate depends only on `rustler`
    // (patched to the shim), never on `dreamvm-native`, so its lowered `#[bif]`
    // routes generated runtime paths through the shim's identical `__private`
    // re-exports. Both facades are tried by their real package name so a Cargo
    // rename is preserved; the shim's package name is literally `rustler`.
    for facade_pkg in ["dreamvm-native", "rustler"] {
        match crate_name(facade_pkg) {
            Ok(FoundCrate::Name(name)) => {
                let facade = Ident::new(&name, Span::call_site());
                return rewrite_runtime_paths(stream, &facade);
            }
            // Compiling the facade crate itself: its own absolute `::dreamvm_*`
            // paths already resolve, so leave the stream untouched.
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
        "dreamvm_bif_traits" => Some("bif_traits"),
        "dreamvm_error" => Some("error"),
        "dreamvm_nif" => Some("nif"),
        "dreamvm_process" => Some("process"),
        "dreamvm_resources" => Some("resources"),
        "dreamvm_term" => Some("term"),
        "erly_symbols" => Some("symbols"),
        "inventory" => Some("inventory"),
        "tokio" => Some("tokio"),
        _ => None,
    }
}

#[cfg(test)]
mod facade_path_tests {
    use super::*;

    #[test]
    fn rewrites_component_paths_recursively_through_a_renamed_facade() {
        let input = quote! {
            fn generated(args: &[::dreamvm_term::Term]) -> ::dreamvm_error::NativeOutcome {
                let _ = (::tokio::runtime::Handle::current(), ::std::time::Duration::ZERO);
                ::inventory::submit! { ::dreamvm_bif_traits::EnvBifRegistration }
            }
        };

        let output =
            rewrite_runtime_paths(input, &Ident::new("sdk", Span::call_site())).to_string();

        assert!(output.contains(":: sdk :: __private :: term :: Term"));
        assert!(output.contains(":: sdk :: __private :: error :: NativeOutcome"));
        assert!(output.contains(":: sdk :: __private :: tokio :: runtime"));
        assert!(output.contains(":: sdk :: __private :: inventory :: submit"));
        assert!(output.contains(":: sdk :: __private :: bif_traits :: EnvBifRegistration"));
        assert!(output.contains(":: std :: time :: Duration"));
    }
}

// ---------------------------------------------------------------------------
// Attribute parsing
// ---------------------------------------------------------------------------

struct BifArgs {
    /// The BEAM module name. Usually a string literal (`module = "erlang"`);
    /// a const-path (`module = crate::SOME_MODULE`) is accepted for the same
    /// reason `cost` accepts one -- a value bound once elsewhere. The Rustler
    /// shim uses the path form so `rustler::init!("Mod")` can supply the module
    /// from a crate-root const while each `#[nif]`-lowered `#[bif]` omits it.
    module: ModuleName,
    /// The BEAM function name, when the site wrote `name = "..."`. `None`
    /// defaults to the Rust fn ident at expansion (the ~90% where they match).
    /// The override population is operators/keywords (`!`, `+`), CamelCase
    /// C-NIF names, and arity-decorated idents (`bif_udp_recv_2` -> `"recv"`).
    name: Option<String>,
    /// The declared BEAM arity, when the site wrote `arity = N`. `None` derives
    /// it from the signature (param count minus the execution-form adjustment).
    /// When present it is cross-checked against the derived value as an
    /// author-facing assertion, not a second source of truth.
    arity: Option<u32>,
    cost: CostExpr,
    /// Whether the site wrote `cost = ...`. Drives the `BifRegistration`'s
    /// [`CostOrigin`], the seam a cost-calibration overlay reads: an explicit
    /// cost is authoritative, a defaulted one is eligible for overlay. `false`
    /// means `cost` is the macro's fallback constant, not an authored value.
    cost_explicit: bool,
    /// Source-level cost shape and spelling retained for cold census tooling.
    declared_cost_kind: DeclaredCostKind,
    declared_cost: Option<String>,
    /// Declaration surface; Rustler sets the private marker during lowering.
    authoring_surface: AuthoringSurface,
    /// When `true`, the user function has `caller: &Pid` as its first
    /// parameter and `table: &mut ProcTable` as its last parameter,
    /// sandwiching the normal Erlang-arity arguments. The generated wrapper
    /// gains two extra parameters (`caller` and `table`) and passes them
    /// through to the inner function. See the crate-level doc for the full
    /// generated shape.
    wants_process: bool,
    /// When `true`, the user function's first parameter is
    /// `env: &mut dyn dreamvm_bif_traits::EnvOps`. The remaining `arity`
    /// parameters are the Erlang-level arguments. The body reaches messaging,
    /// monitoring, timers, and registration through this handle instead of
    /// driving `ProcessTable` directly.
    ///
    /// The pole is `NoSuspend` by construction: `EnvOps` carries no suspend
    /// verb, so a `#[bif]` body cannot park (`03-env-and-suspend.md`).
    /// Mutually exclusive with `wants_process` (that form's `&mut ProcessTable`
    /// is the same borrow the `Env` already holds) and with `dirty` (a dirty
    /// body crosses a thread boundary and can borrow neither).
    wants_env: bool,
    /// Dirty-scheduler class. `Normal` is the default in-scheduler BIF;
    /// `DirtyCpu` / `DirtyIo` offload the body behind a cancellable trap (see
    /// the crate-level "dirty BIF" doc). Their codegen is identical: both use
    /// Tokio's tracked blocking pool when present and the bounded standard
    /// fallback otherwise.
    schedule: Schedule,
    /// Which component owns reduction charging beyond ordinary descriptor
    /// dispatch. This is registration metadata only; generated runtime paths
    /// never branch on it.
    charge_owner: ChargeOwner,
    /// Optional capability tag (ADR 0036). `Some(tag)` gates this BIF's presence
    /// on `tag` being in the VM's construction-time capability set, so the BIF
    /// is absent -- not merely erroring -- on a VM without it. `None` (the
    /// default) is an unconditional BIF. Only supported on the plain (no
    /// `wants_env` / `wants_process`) form for now (ADR 0036 scope).
    capability: Option<String>,
}

/// The scheduling class of a `#[bif]`, selected by the optional
/// `schedule = "dirty_cpu" | "dirty_io"` attribute.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Schedule {
    /// Default: runs on the scheduler thread in the dispatch loop.
    Normal,
    /// Dirty-CPU: a long compute body offloaded to the blocking pool.
    DirtyCpu,
    /// Dirty-IO: a blocking-IO body offloaded to the blocking pool.
    DirtyIo,
}

/// Reduction charge owner selected by the optional `charge_owner` attribute.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ChargeOwner {
    Descriptor,
    Body,
    Continuation,
    Intercept,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum DeclaredCostKind {
    Default,
    Literal,
    ConstPath,
    DynamicDsl,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthoringSurface {
    DreamBif,
    Rustler,
}

impl Schedule {
    fn is_dirty(self) -> bool {
        matches!(self, Schedule::DirtyCpu | Schedule::DirtyIo)
    }
}

/// The BEAM module name written on a `#[bif]`.
///
/// A string literal is the common case; a const-path (`module = crate::X`)
/// resolves to a `&'static str` const in the consumer's scope, mirroring the
/// `cost = SOME_CONST` form. Both lower to a `&'static str` expression, so the
/// generated metadata/registration accept either uniformly.
enum ModuleName {
    Literal(String),
    Path(syn::Path),
}

impl ModuleName {
    /// The module as a `&'static str` expression for the generated code.
    fn to_token(&self) -> TokenStream2 {
        match self {
            ModuleName::Literal(s) => quote! { #s },
            ModuleName::Path(path) => quote! { #path },
        }
    }
}

fn parse_bif_args(attr: TokenStream2) -> syn::Result<BifArgs> {
    let parser = Punctuated::<Meta, Token![,]>::parse_terminated;
    let metas = parser.parse2(attr)?;

    let mut module: Option<ModuleName> = None;
    let mut name: Option<String> = None;
    let mut arity: Option<u32> = None;
    let mut cost: Option<CostExpr> = None;
    let mut declared_cost_kind = DeclaredCostKind::Default;
    let mut declared_cost: Option<String> = None;
    let mut authoring_surface = AuthoringSurface::DreamBif;
    let mut wants_process: bool = false;
    let mut wants_env: bool = false;
    let mut schedule: Schedule = Schedule::Normal;
    let mut charge_owner: Option<ChargeOwner> = None;
    let mut capability: Option<String> = None;

    for meta in &metas {
        match meta {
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
                    "cost" => {
                        cost = Some(match lit {
                            Lit::Int(n) => {
                                declared_cost_kind = DeclaredCostKind::Literal;
                                declared_cost = Some(n.to_string());
                                CostExpr::Literal(n.base10_parse::<u32>()?)
                            }
                            Lit::Str(s) => {
                                declared_cost_kind = DeclaredCostKind::DynamicDsl;
                                declared_cost = Some(s.value());
                                CostExpr::parse_dsl(&s.value())
                                    .map_err(|e| syn::Error::new_spanned(lit, e))?
                            }
                            _ => {
                                return Err(syn::Error::new_spanned(
                                    lit,
                                    "cost must be an integer literal or a DSL string",
                                ));
                            }
                        });
                    }
                    "__dreamvm_authoring" => {
                        if let Lit::Str(s) = lit
                            && s.value() == "rustler"
                        {
                            authoring_surface = AuthoringSurface::Rustler;
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "__dreamvm_authoring is an internal marker and must be \"rustler\"",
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
                    "wants_env" => {
                        if let Lit::Bool(b) = lit {
                            wants_env = b.value();
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "wants_env must be a bool literal (`true` or `false`)",
                            ));
                        }
                    }
                    "schedule" => {
                        if let Lit::Str(s) = lit {
                            schedule = match s.value().as_str() {
                                "dirty_cpu" => Schedule::DirtyCpu,
                                "dirty_io" => Schedule::DirtyIo,
                                other => {
                                    return Err(syn::Error::new_spanned(
                                        lit,
                                        format!(
                                            "schedule must be \"dirty_cpu\" or \"dirty_io\", got {other:?}"
                                        ),
                                    ));
                                }
                            };
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "schedule must be a string literal (\"dirty_cpu\" or \"dirty_io\")",
                            ));
                        }
                    }
                    "charge_owner" => {
                        if charge_owner.is_some() {
                            return Err(syn::Error::new_spanned(
                                path,
                                "duplicate #[bif] key `charge_owner`",
                            ));
                        }
                        if let Lit::Str(s) = lit {
                            charge_owner = Some(match s.value().as_str() {
                                "descriptor" => ChargeOwner::Descriptor,
                                "body" => ChargeOwner::Body,
                                "continuation" => ChargeOwner::Continuation,
                                "intercept" => ChargeOwner::Intercept,
                                other => {
                                    return Err(syn::Error::new_spanned(
                                        lit,
                                        format!(
                                            "charge_owner must be \"descriptor\", \"body\", \
                                             \"continuation\", or \"intercept\", got {other:?}"
                                        ),
                                    ));
                                }
                            });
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
                    other => {
                        return Err(syn::Error::new_spanned(
                            path,
                            format!("unknown #[bif] key `{other}`"),
                        ));
                    }
                }
            }
            // Special path-valued cases: `cost = SOME_CONST` and
            // `module = crate::SOME_MODULE` (a const path rather than a
            // literal). Both let a value be bound once elsewhere and shared:
            // `cost` across a BIF family, `module` by `rustler::init!` at the
            // crate root so each `#[nif]`-lowered `#[bif]` omits it. The other
            // keys are fixed-shape (string / int / bool literals) and stay
            // strict.
            Meta::NameValue(MetaNameValue {
                path,
                value: Expr::Path(expr_path),
                ..
            }) if path
                .get_ident()
                .is_some_and(|i| i == "cost" || i == "module") =>
            {
                if path.is_ident("cost") {
                    declared_cost_kind = DeclaredCostKind::ConstPath;
                    declared_cost = Some(quote! { #expr_path }.to_string().replace(' ', ""));
                    cost = Some(CostExpr::Path(expr_path.path.clone()));
                } else {
                    module = Some(ModuleName::Path(expr_path.path.clone()));
                }
            }
            other => {
                return Err(syn::Error::new_spanned(
                    other,
                    "expected key = value pair in #[bif(...)]",
                ));
            }
        }
    }

    // `module` is the one field the macro cannot derive from the signature.
    // When omitted it defaults to the crate-root convention const
    // `crate::__BIF_MODULE`, which the statement form `bif_module!("mod");`
    // defines -- one module per crate. A crate that neither writes `module =`
    // nor declares `bif_module!` gets a clear "cannot find value `__BIF_MODULE`"
    // from the missing const. (`name`, `arity`, `cost` are resolved in
    // `expand_bif`.)
    let module = module.unwrap_or_else(|| {
        let const_ident = Ident::new(NATIVE_BIF_MODULE_CONST, Span::call_site());
        ModuleName::Path(syn::parse_quote!(crate::#const_ident))
    });

    // An absent `cost` defaults to the macro's fallback constant. `cost_explicit`
    // records which case applied so `expand_bif` can stamp the registration's
    // `CostOrigin`.
    let cost_explicit = cost.is_some();
    let cost = cost.unwrap_or(CostExpr::Literal(DEFAULT_BIF_COST));

    Ok(BifArgs {
        module,
        name,
        arity,
        cost,
        cost_explicit,
        declared_cost_kind,
        declared_cost,
        authoring_surface,
        wants_process,
        wants_env,
        schedule,
        charge_owner: charge_owner.unwrap_or(ChargeOwner::Descriptor),
        capability,
    })
}

// ---------------------------------------------------------------------------
// Macro expansion
// ---------------------------------------------------------------------------

fn expand_bif(attr: TokenStream2, user_fn: ItemFn) -> syn::Result<TokenStream2> {
    let args = parse_bif_args(attr)?;

    // A dirty BIF's body crosses a worker-thread boundary. It cannot also be
    // `wants_process`: the calling process and
    // table are borrows that do not cross threads, and the whole point of the
    // dirty class is that the closure carries owned data + the cancel token
    // only, never `Env`. Reject the combination loudly rather than emit code
    // that cannot compile with a confusing downstream error.
    if args.schedule.is_dirty() && args.wants_process {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            "#[bif(schedule = \"dirty_*\")] is incompatible with wants_process: a dirty \
             closure crosses a thread boundary and cannot borrow the process/table -- \
             it carries owned args + the cancel token only",
        ));
    }

    // `wants_env` is the same borrow as `wants_process`, expressed through one
    // handle instead of two loose halves, so the two forms are alternatives, not
    // a combination. And a dirty body crosses a thread boundary, so it can hold
    // neither.
    if args.wants_env && args.wants_process {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            "#[bif(wants_env = true)] is incompatible with wants_process: the `Env` already \
             holds the process and the table -- reach them through the env verbs, or use \
             wants_process, not both",
        ));
    }
    if args.wants_env && args.schedule.is_dirty() {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            "#[bif(schedule = \"dirty_*\")] is incompatible with wants_env: a dirty closure \
             crosses a thread boundary and cannot borrow the `Env` -- it carries owned args \
             + the cancel token only",
        ));
    }
    // ADR 0036 scope: the capability tag is wired for the plain BifRegistration
    // inventory only. The Env/Process inventories gain the identical field when a
    // veneer verb first needs a tagged env- or process-shaped BIF; until then,
    // reject the combination loudly rather than silently drop the tag.
    if args.capability.is_some() && (args.wants_env || args.wants_process) {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            "#[bif(capability = \"...\")] is currently supported only on the plain form \
             (no wants_env / wants_process). A tagged BIF that needs process context is \
             a future extension of ADR 0036's capability axis to the Env/Process registries",
        ));
    }

    // Resolve arity from the signature, cross-checking a declared value.
    //
    // The Rust parameter count is `arity` plus a fixed execution-form
    // adjustment:
    //
    // - `wants_process = true`: `arity + 2` -- `caller: &Pid` prepended and
    //   `table: &mut ProcTable` appended, sandwiching the `arity` Erlang args.
    // - `wants_env` / dirty (`schedule = "dirty_*"`): `arity + 1` -- one leading
    //   `env: &mut dyn EnvOps`, or one trailing `token: CancelToken`.
    // - Normal BIF: `arity` exactly.
    //
    // With `arity` declared, the count is checked against `arity + adjustment`
    // (the historic diagnostic, unchanged). With `arity` omitted, the same
    // arithmetic runs backwards -- `arity = param_count - adjustment` -- so the
    // one number the reader would otherwise repeat is read off the signature.
    let param_count = user_fn.sig.inputs.len() as u32;
    let form_adjustment: u32 = if args.wants_process {
        2
    } else if args.wants_env || args.schedule.is_dirty() {
        1
    } else {
        0
    };
    let arity: u32 = match args.arity {
        Some(declared) => {
            let expected_param_count = declared + form_adjustment;
            if param_count != expected_param_count {
                let msg = if args.wants_process {
                    format!(
                        "#[bif(arity = {declared}, wants_process = true)] but function has {param_count} parameter(s) \
                         (expected {expected_param_count} = arity + 2: caller + {declared} Erlang arg(s) + table)",
                    )
                } else if args.wants_env {
                    format!(
                        "#[bif(arity = {declared}, wants_env = true)] but function has {param_count} parameter(s) \
                         (expected {expected_param_count} = arity + 1: env: &mut dyn EnvOps + {declared} Erlang arg(s))",
                    )
                } else if args.schedule.is_dirty() {
                    format!(
                        "#[bif(arity = {declared}, schedule = \"dirty_*\")] but function has {param_count} parameter(s) \
                         (expected {expected_param_count} = arity + 1: {declared} Erlang arg(s) + a trailing token: CancelToken)",
                    )
                } else {
                    format!(
                        "#[bif(arity = {declared})] but function has {param_count} parameter(s)",
                    )
                };
                return Err(syn::Error::new_spanned(&user_fn.sig, msg));
            }
            declared
        }
        None => param_count.checked_sub(form_adjustment).ok_or_else(|| {
            // Too few parameters to carry the execution form's fixed context.
            // The signature cannot yield a non-negative arity, so there is no
            // value to derive -- report the shortfall rather than underflow.
            let need = if args.wants_process {
                "a leading caller: &Pid and a trailing table: &mut ProcTable"
            } else if args.wants_env {
                "a leading env: &mut dyn EnvOps"
            } else {
                "a trailing token: CancelToken"
            };
            syn::Error::new_spanned(
                &user_fn.sig,
                format!(
                    "#[bif] with this execution form needs at least {form_adjustment} parameter(s) for {need}, \
                     but the function has {param_count}; add the context parameter(s) or an explicit `arity = N`",
                ),
            )
        })?,
    };

    // Resolve the BEAM function name: the fn ident by default, an explicit
    // `name = "..."` when the BEAM name is not a valid Rust ident (operators,
    // keywords), is a CamelCase C-NIF name, or is arity-decorated. This never
    // touches a generated symbol -- those derive from the fn ident, not the
    // BEAM name -- so defaulting only fills the metadata/registration strings.
    let resolved_name = args
        .name
        .clone()
        .unwrap_or_else(|| user_fn.sig.ident.to_string());

    // Dirty type discipline: the Erlang argument parameters must be owned. The
    // closure captures them and moves them to the blocking pool, so a borrowed
    // parameter (`&[u8]`, `&str`, `&T`, or `TermRef<'_>`) -- which aliases the
    // input `Term`'s heap backing -- cannot cross the thread boundary (not
    // `Send + 'static`, and a UAF risk once the killed process's heap reclaims).
    // Reject borrowed views here with a clear, spanned error rather than let it
    // surface as an opaque "closure is not Send" failure deep in the generated
    // code. The trailing `token: CancelToken` parameter is exempt (it is owned).
    if args.schedule.is_dirty() {
        let erlang_arg_count = arity as usize;
        for input in user_fn.sig.inputs.iter().take(erlang_arg_count) {
            if let FnArg::Typed(pat_type) = input
                && is_borrowed_bif_arg_type(&pat_type.ty)
            {
                return Err(syn::Error::new_spanned(
                    &pat_type.ty,
                    "a dirty BIF argument must be owned, such as `OwnedTerm`, `Bytes`, `String`, or `i64`; \
                     Rust references, `TermRef`, and types with visible non-`'static` lifetimes borrow the input term and cannot move to the blocking pool",
                ));
            }
        }
    }

    // Collect all parameter names (or synthesise argN for complex patterns).
    let mut all_param_names: Vec<Ident> = Vec::new();
    for (i, input) in user_fn.sig.inputs.iter().enumerate() {
        match input {
            FnArg::Typed(pat_type) => match pat_type.pat.as_ref() {
                Pat::Ident(PatIdent { ident, .. }) => all_param_names.push(ident.clone()),
                _ => all_param_names.push(format_ident!("arg{}", i)),
            },
            FnArg::Receiver(r) => {
                return Err(syn::Error::new_spanned(
                    r,
                    "#[bif] functions must not have a self receiver",
                ));
            }
        }
    }

    // Split param lists by BIF kind:
    //   `wants_process`: caller = [0], erlang = [1..=arity], table = [arity+1].
    //   dirty:           erlang = [0..arity], token = [arity].
    //   normal:          all params are the Erlang params.
    let arity_usize = arity as usize;
    let (caller_name, erlang_param_names, table_name, token_name): (
        Option<Ident>,
        Vec<Ident>,
        Option<Ident>,
        Option<Ident>,
    ) = if args.wants_process {
        let caller = all_param_names[0].clone();
        let erlang: Vec<Ident> = all_param_names[1..1 + arity_usize].to_vec();
        let table = all_param_names[1 + arity_usize].clone();
        (Some(caller), erlang, Some(table), None)
    } else if args.wants_env {
        // `env` leads; the Erlang args follow. `caller_name` carries the `env`
        // parameter's ident (it plays the same "context, not an Erlang arg"
        // role the `wants_process` caller does).
        let env = all_param_names[0].clone();
        let erlang: Vec<Ident> = all_param_names[1..1 + arity_usize].to_vec();
        (Some(env), erlang, None, None)
    } else if args.schedule.is_dirty() {
        let erlang: Vec<Ident> = all_param_names[..arity_usize].to_vec();
        let token = all_param_names[arity_usize].clone();
        (None, erlang, None, Some(token))
    } else {
        (None, all_param_names.clone(), None, None)
    };

    // Collect parameter types for the cost function signature.
    // For `wants_process`, cost only sees the middle `arity` params; for dirty,
    // the leading `arity` params (the token trails).
    let all_param_types: Vec<&Type> = user_fn
        .sig
        .inputs
        .iter()
        .map(|input| match input {
            FnArg::Typed(pt) => &*pt.ty,
            FnArg::Receiver(_) => unreachable!(),
        })
        .collect();

    let erlang_param_types: Vec<&Type> = if args.wants_process || args.wants_env {
        all_param_types[1..1 + arity_usize].to_vec()
    } else if args.schedule.is_dirty() {
        all_param_types[..arity_usize].to_vec()
    } else {
        all_param_types.clone()
    };

    if !args.schedule.is_dirty() {
        for ty in &erlang_param_types {
            if matches!(ty, Type::Reference(reference) if reference.mutability.is_some()) {
                return Err(syn::Error::new_spanned(
                    ty,
                    "a synchronous typed BIF argument may borrow immutably (`&str` or `&[u8]`) or own its decoded value, but it cannot borrow a BEAM term mutably",
                ));
            }
        }
    }

    for ty in &erlang_param_types {
        if contains_vec_u8(ty) {
            return Err(syn::Error::new_spanned(
                ty,
                "a typed BIF argument containing `Vec<u8>` is ambiguous: it decodes a BEAM list, not a binary; use `ByteList` for an intentional byte list or `Bytes` for binary data",
            ));
        }
    }

    let orig_name = &user_fn.sig.ident;
    let inner_name = format_ident!("{}_inner", orig_name);
    let wrapper_name = format_ident!("{}_bif", orig_name);
    let cost_fn_name = format_ident!("{}_cost", orig_name);
    let shim_name = format_ident!("{}_shim", orig_name);

    let inner_fn = build_inner_fn(&user_fn, &inner_name);
    let cost_fn = build_cost_fn(&cost_fn_name, &erlang_param_names, &args.cost)?;

    let is_result = is_result_return(&user_fn.sig.output);
    // `is_bif_return` is true when the inner function already returns
    // `Result<NativeOutcome, Exception>`. In that case the shim must not wrap
    // the success value again: it is already the complete return/trap outcome.
    let is_native_outcome = is_native_outcome_result(&user_fn.sig.output);
    // BIFs may expose codec values directly. Raw `Term` remains the explicit
    // escape hatch. Dirty bodies encode their owned result on the blocking
    // worker before detaching the term for the scheduler handoff.
    let typed_return = !is_native_outcome
        && match return_value_type(&user_fn.sig.output) {
            Some(ty) => !is_raw_term_type(ty),
            None => true,
        };
    if typed_return
        && let Some(ty) = return_value_type(&user_fn.sig.output)
        && contains_vec_u8(ty)
    {
        return Err(syn::Error::new_spanned(
            ty,
            "a typed BIF return containing `Vec<u8>` is ambiguous: it encodes a BEAM list, not a binary; use `ByteList` for an intentional byte list or `Bytes` for binary data",
        ));
    }
    if typed_return && let Some(ty @ Type::Reference(_)) = return_value_type(&user_fn.sig.output) {
        return Err(syn::Error::new_spanned(
            ty,
            "a typed BIF return value must be owned and implement `Encode`; return `String` or `Bytes` instead of a borrowed value",
        ));
    }
    // The fast entry (`bif_X_bif`, the monomorphized pool/JIT wrapper returning
    // a bare `Term`) is emitted only for pure/non-trapping BIFs. A trapping/HO BIF
    // (`is_bif_return`) cannot carry `Trap`/`ApplyFunCall` through a `-> Term`
    // signature, so it dispatches through the full shim without a fast entry.
    let wrapper_fn = if is_native_outcome || args.schedule.is_dirty() || args.wants_env {
        // A dirty BIF returns `Trap` from its shim (like a trapping BIF), so it
        // cannot carry the outcome through a bare-`Term` fast wrapper. No fast
        // entry -- it always dispatches through the full shim.
        //
        // A `wants_env` BIF likewise has no fast entry: the pool/JIT wrapper's
        // `-> Term` signature carries no `Env`, and the `Env` is exactly what
        // the body needs. It always dispatches through the process-BIF table.
        quote! {}
    } else if args.wants_process {
        let caller = caller_name
            .as_ref()
            .expect("wants_process guarantees caller_name is Some")
            .clone();
        let table = table_name
            .as_ref()
            .expect("wants_process guarantees table_name is Some")
            .clone();
        // Extract the concrete table type from the last parameter's type.
        // We use all_param_types (not erlang_param_types) since the table is the
        // last param in the full list.
        let table_type = all_param_types
            .last()
            .expect("wants_process guarantees at least 2 params (caller + table)");
        build_process_wrapper_fn(
            &wrapper_name,
            &inner_name,
            &cost_fn_name,
            &caller,
            &erlang_param_names,
            &erlang_param_types,
            &table,
            table_type,
            arity,
            is_result,
            typed_return,
        )
    } else {
        build_wrapper_fn(
            &wrapper_name,
            &inner_name,
            &cost_fn_name,
            &erlang_param_names,
            &erlang_param_types,
            arity,
            is_result,
            typed_return,
        )
    };

    // Metadata constants for the MFA triple. Useful for introspection.
    let module_str = args.module.to_token();
    let bif_name_str = &resolved_name;
    let arity_val = arity;
    let module_const = format_ident!("{}_MODULE", orig_name.to_string().to_uppercase());
    let name_const = format_ident!("{}_NAME", orig_name.to_string().to_uppercase());
    let arity_const = format_ident!("{}_ARITY", orig_name.to_string().to_uppercase());
    let bif_const = format_ident!("{}_BIF", orig_name.to_string().to_uppercase());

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
        pub const #bif_const: ::dreamvm_error::BifDeclaration =
            ::dreamvm_error::BifDeclaration {
                module: #module_str,
                function: #bif_name_str,
                arity: #arity_val,
                native_impl: env!("CARGO_PKG_NAME"),
            };
    };

    let declaration_submit = quote! {
        ::inventory::submit! {
            ::dreamvm_error::BifDeclaration {
                module: #module_str,
                function: #bif_name_str,
                arity: #arity_val,
                native_impl: env!("CARGO_PKG_NAME"),
            }
        }
    };

    // Per-registry shim: a thin `&[Term] -> NativeOutcome` (normal / dirty) or
    // `(&Pid, &[Term], &mut TABLE) -> NativeOutcome` (wants_process) wrapper.
    // Used by the BIF registries so declarations and registry entries cannot
    // drift apart. A dirty BIF gets a distinct shim that
    // decodes owned args, offloads to the blocking pool, and returns a
    // cancellable `Trap`.
    let shim_fn = if args.wants_env {
        build_env_shim_fn(
            &shim_name,
            &inner_name,
            caller_name
                .as_ref()
                .expect("wants_env implies an env param"),
            &erlang_param_names,
            &erlang_param_types,
            arity,
            is_result,
            is_native_outcome,
            typed_return,
        )
    } else if args.schedule.is_dirty() {
        build_dirty_shim_fn(
            &shim_name,
            &inner_name,
            &erlang_param_names,
            &erlang_param_types,
            token_name.as_ref().expect("dirty guarantees a token param"),
            arity,
            DirtyReturnMode::new(is_result, typed_return),
        )
    } else {
        build_shim_fn(
            &shim_name,
            &inner_name,
            args.wants_process,
            caller_name.as_ref(),
            &erlang_param_names,
            &erlang_param_types,
            table_name.as_ref(),
            all_param_types.last().map(|v| &**v),
            all_param_types.first().map(|v| &**v),
            arity,
            is_result,
            is_native_outcome,
            typed_return,
        )
    };

    // Inventory registration. Both arms emit an `inventory::submit!` so the
    // dispatch tables build from collected registrations, not hand-curated
    // static arrays:
    //   - non-process BIFs -> `::dreamvm_error::BifRegistration`, walked by
    //     `BifTable::new`.
    //   - `wants_process = true` BIFs -> `::dreamvm_process::ProcessBifRegistration`
    //     (a `ProcessBifFn`-typed body over `&mut ProcessTable`), walked by
    //     `ProcessBifTable::new`.
    //
    // The static cost token is the cost expression as a constant. For literal
    // and path costs this is a compile-time constant. For DSL expressions
    // (e.g. `len(arg1) / 16`) -- none exist in current BIF crates; they are
    // doc/test-only -- the static cost falls back to 0u32.
    // A dynamic cost (one referencing `len(argN)`) needs a runtime `BifCostFn`
    // so the production dispatch path can charge in proportion to the live
    // input size. A constant cost (`Literal`/`Path`)
    // folds to a `u32` and registers `cost_fn: None`. The slice adapter
    // bridges the per-arg `<name>_cost(&arg1, ...)` signature to the
    // `fn(&[Term]) -> u32` shape the registry stores.
    let cost_is_dynamic = args.cost.is_dynamic();
    let cost_slice_fn_name = format_ident!("{}_cost_slice", orig_name);
    let cost_slice_fn = if cost_is_dynamic {
        let cost_slice_args: Vec<TokenStream2> =
            (0..arity as usize).map(|i| quote! { &args[#i] }).collect();
        quote! {
            /// Size-proportional cost adapter (generated by `#[bif]` for a
            /// dynamic `len(argN)` cost). Bridges the per-arg `_cost` fn to
            /// the `fn(&[Term]) -> u32` shape stored in BIF registrations.
            #[doc(hidden)]
            #[inline]
            fn #cost_slice_fn_name(args: &[::dreamvm_term::Term]) -> u32 {
                debug_assert_eq!(
                    args.len(),
                    #arity_val as usize,
                    "cost fn {} called with wrong argument count",
                    stringify!(#cost_slice_fn_name),
                );
                #cost_fn_name(#(#cost_slice_args),*)
            }
        }
    } else {
        quote! {}
    };
    let cost_fn_token = if cost_is_dynamic {
        quote! { ::core::option::Option::Some(#cost_slice_fn_name as ::dreamvm_error::BifCostFn) }
    } else {
        quote! { ::core::option::Option::None }
    };

    // Complete cold cost metadata shared by all three registration poles.
    // Runtime dispatch/accounting never reads this record.
    let cost_origin_token = if args.cost_explicit {
        quote! { ::dreamvm_error::CostOrigin::Explicit }
    } else {
        quote! { ::dreamvm_error::CostOrigin::Default }
    };
    let charge_owner_token = match args.charge_owner {
        ChargeOwner::Descriptor => {
            quote! { ::dreamvm_error::ReductionChargeOwner::DispatchDescriptor }
        }
        ChargeOwner::Body => {
            quote! { ::dreamvm_error::ReductionChargeOwner::DispatchDescriptorAndBody }
        }
        ChargeOwner::Continuation => {
            quote! { ::dreamvm_error::ReductionChargeOwner::DispatchDescriptorAndContinuation }
        }
        ChargeOwner::Intercept => {
            quote! { ::dreamvm_error::ReductionChargeOwner::RuntimeIntercept }
        }
    };
    let schedule_token = match args.schedule {
        Schedule::Normal => quote! { ::dreamvm_error::BifSchedule::Normal },
        Schedule::DirtyCpu => quote! { ::dreamvm_error::BifSchedule::DirtyCpu },
        Schedule::DirtyIo => quote! { ::dreamvm_error::BifSchedule::DirtyIo },
    };
    let authoring_surface_token = match args.authoring_surface {
        AuthoringSurface::DreamBif => {
            quote! { ::dreamvm_error::NativeAuthoringSurface::DreamBif }
        }
        AuthoringSurface::Rustler => {
            quote! { ::dreamvm_error::NativeAuthoringSurface::Rustler }
        }
    };
    let declared_cost_kind_token = match args.declared_cost_kind {
        DeclaredCostKind::Default => quote! { ::dreamvm_error::DeclaredBifCostKind::Default },
        DeclaredCostKind::Literal => quote! { ::dreamvm_error::DeclaredBifCostKind::Literal },
        DeclaredCostKind::ConstPath => quote! { ::dreamvm_error::DeclaredBifCostKind::ConstPath },
        DeclaredCostKind::DynamicDsl => quote! { ::dreamvm_error::DeclaredBifCostKind::DynamicDsl },
    };
    let declared_cost_token = match &args.declared_cost {
        Some(spelling) => quote! { ::core::option::Option::Some(#spelling) },
        None => quote! { ::core::option::Option::None },
    };
    let cost_metadata_token = quote! {
        ::dreamvm_error::BifCostMetadata::declared(
            #cost_origin_token,
            #charge_owner_token,
            #schedule_token,
            #authoring_surface_token,
            #declared_cost_kind_token,
            #declared_cost_token,
        )
    };

    let inventory_submit = if args.wants_env {
        // Env-holding BIFs register against `dreamvm_bif_traits::
        // EnvBifRegistration` -- a distinct inventory from the `wants_process`
        // one because the body signature differs (`&mut dyn EnvOps` in place of
        // the `(&Pid, &mut ProcessTable)` pair). `ProcessBifTable::new` folds
        // both inventories into ONE index space, so lookup / cost / IR hinting
        // do not care which pole a process-context BIF came from.
        //
        let static_cost_token = args.cost.to_static_cost_token();
        quote! {
            ::inventory::submit! {
                ::dreamvm_bif_traits::EnvBifRegistration {
                    module: #module_str,
                    function: #bif_name_str,
                    arity: #arity_val,
                    cost: #static_cost_token,
                    cost_fn: #cost_fn_token,
                    cost_metadata: #cost_metadata_token,
                    func: #shim_name,
                    origin: ::core::module_path!(),
                    native_impl: ::core::env!("CARGO_PKG_NAME"),
                }
            }
        }
    } else if args.wants_process {
        // Process-aware BIFs use `ProcessBifFn` (a `(&Pid, &[Term], &mut
        // ProcessTable)` signature) and are collected as
        // `ProcessBifRegistration` rather than the stateless `BifRegistration`.
        // The shared type lives in `dreamvm-process` (both `dreamvm-bif-erlang`
        // and `dreamvm-bif-ssl` depend on it); the type reference resolves in
        // the consumer's link context, exactly like the `dreamvm-error` path.
        //
        // `origin` is `module_path!()` at the submission site so a
        // duplicate-MFA collision across crates names both sides.
        let static_cost_token = args.cost.to_static_cost_token();
        quote! {
            ::inventory::submit! {
                ::dreamvm_process::ProcessBifRegistration {
                    module: #module_str,
                    function: #bif_name_str,
                    arity: #arity_val,
                    cost: #static_cost_token,
                    cost_fn: #cost_fn_token,
                    cost_metadata: #cost_metadata_token,
                    func: #shim_name,
                    origin: ::core::module_path!(),
                    native_impl: ::core::env!("CARGO_PKG_NAME"),
                }
            }
        }
    } else {
        let static_cost_token = args.cost.to_static_cost_token();
        let capability_token = match &args.capability {
            Some(tag) => quote! { ::core::option::Option::Some(#tag) },
            None => quote! { ::core::option::Option::None },
        };
        quote! {
            ::inventory::submit! {
                ::dreamvm_error::BifRegistration {
                    module: #module_str,
                    function: #bif_name_str,
                    arity: #arity_val,
                    cost: #static_cost_token,
                    cost_fn: #cost_fn_token,
                    func: #shim_name,
                    cost_metadata: #cost_metadata_token,
                    capability: #capability_token,
                    native_impl: ::core::env!("CARGO_PKG_NAME"),
                    origin: ::core::module_path!(),
                }
            }
        }
    };

    Ok(quote! {
        #inner_fn
        #cost_fn
        #cost_slice_fn
        #wrapper_fn
        #shim_fn
        #metadata
        #declaration_submit
        #inventory_submit
    })
}

// ---------------------------------------------------------------------------
// Inner function
// ---------------------------------------------------------------------------

fn build_inner_fn(user_fn: &ItemFn, inner_name: &Ident) -> TokenStream2 {
    let vis = &user_fn.vis;
    let attrs = &user_fn.attrs;
    let inputs = &user_fn.sig.inputs;
    let generics = &user_fn.sig.generics;
    let ret = &user_fn.sig.output;
    let asyncness = &user_fn.sig.asyncness;
    let block = &user_fn.block;

    // The inner fn is an implementation detail of the macro; mark it
    // doc-hidden so it doesn't surface as part of the crate's public API
    // even when the user wrote `pub fn`. The wrapper is the public entry.
    quote! {
        #(#attrs)*
        #[doc(hidden)]
        #vis #asyncness fn #inner_name #generics (#inputs) #ret
        #block
    }
}

// ---------------------------------------------------------------------------
// Registry shim
//
// A thin `&[Term] -> Result<Term, Exception>` (or the `wants_process` triple)
// wrapper used by `BIF_REGISTRY` / `PROCESS_BIF_REGISTRY`. The wrapper asserts
// arity, prepares the declared arguments, and calls the inner function. It does
// not charge reductions or catch panics; those live on the policy-aware
// `bif_X_bif` wrapper for the dispatch-loop path.
// ---------------------------------------------------------------------------

/// Decode synchronous BIF arguments according to their declared Rust types.
///
/// A raw `Term` is cloned unchanged and `&Term` borrows the incoming value.
/// Other borrowed types use `DecodeRef` and remain valid only for the inner
/// call. Every other type uses `Decode`. `on_error` is emitted inside the
/// conversion failure arm and may refer to `__e`.
fn build_sync_arg_decodes(
    param_names: &[Ident],
    param_types: &[&Type],
    on_error: &TokenStream2,
) -> Vec<TokenStream2> {
    param_names
        .iter()
        .zip(param_types.iter())
        .enumerate()
        .map(|(index, (name, ty))| {
            if is_raw_term_type(ty) {
                return quote! { let #name = args[#index].clone(); };
            }
            if matches!(ty, Type::Reference(reference) if is_raw_term_type(&reference.elem)) {
                return quote! { let #name: #ty = &args[#index]; };
            }
            let decode = if is_borrowed_bif_arg_type(ty) {
                quote! {
                    ::dreamvm_nif::DecodeRef::decode_ref(
                        ::dreamvm_nif::TermRef::new(&args[#index]),
                    )
                }
            } else {
                quote! {
                    ::dreamvm_nif::Decode::decode(
                        ::dreamvm_nif::TermRef::new(&args[#index]),
                    )
                }
            };
            quote! {
                let #name: #ty = match #decode {
                    ::std::result::Result::Ok(__value) => __value,
                    ::std::result::Result::Err(__e) => { #on_error }
                };
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
fn build_shim_fn(
    shim_name: &Ident,
    inner_name: &Ident,
    wants_process: bool,
    caller_name: Option<&Ident>,
    erlang_param_names: &[Ident],
    erlang_param_types: &[&Type],
    table_name: Option<&Ident>,
    table_type: Option<&Type>,
    caller_type: Option<&Type>,
    arity: u32,
    is_result: bool,
    is_native_outcome: bool,
    typed_return: bool,
) -> TokenStream2 {
    let decode_error = quote! {
        return ::dreamvm_error::NativeOutcome::Except(::core::convert::Into::into(__e));
    };
    let arg_decodes = build_sync_arg_decodes(erlang_param_names, erlang_param_types, &decode_error);
    let raw_call = if wants_process {
        let caller = caller_name.expect("wants_process implies caller_name");
        let table = table_name.expect("wants_process implies table_name");
        quote! {
            #inner_name(
                #caller,
                #( #erlang_param_names, )*
                #table,
            )
        }
    } else {
        quote! {
            #inner_name( #( #erlang_param_names, )* )
        }
    };
    // The shim returns `NativeOutcome` directly. The outcome protocol folds
    // the synchronous-raise path into `NativeOutcome::Except`, so there is no
    // outer `Result`. Fold the inner body here:
    //   - `Result<NativeOutcome, Exception>` (is_bif_return = true, trapping/HO
    //     BIFs): the Ok payload is already a `NativeOutcome`; map `Err` to
    //     `Except`.
    //   - `Result<Term, Exception>` (is_result = true, normal): `Ok(t)` ->
    //     `Return(t)`, `Err(e)` -> `Except(e)`.
    //   - bare `Term` (is_result = false): `Return(t)`.
    // The `Err` arm is `.into()`-converted to `Exception`, so any error type
    // that is `Into<Exception>` works, not only `Exception` itself. This is
    // additive: `Exception: Into<Exception>` is the identity conversion, so
    // existing `Result<T, Exception>` bodies are unchanged. It is what lets a
    // Rustler NIF's `Result<T, rustler::Error>` compile against the shim (whose
    // `Error` implements `From<Error> for Exception`).
    let inner_call = if is_native_outcome {
        quote! {
            match #raw_call {
                ::std::result::Result::Ok(__outcome) => __outcome,
                ::std::result::Result::Err(__exc) => {
                    ::dreamvm_error::NativeOutcome::Except(::core::convert::Into::into(__exc))
                }
            }
        }
    } else if is_result {
        if typed_return {
            quote! {
                match #raw_call {
                    ::std::result::Result::Ok(__value) => ::dreamvm_error::NativeOutcome::Return(
                        ::dreamvm_nif::encode_owned_to_term(__value),
                    ),
                    ::std::result::Result::Err(__exc) => {
                        ::dreamvm_error::NativeOutcome::Except(::core::convert::Into::into(__exc))
                    }
                }
            }
        } else {
            quote! {
                match #raw_call {
                    ::std::result::Result::Ok(__term) => ::dreamvm_error::NativeOutcome::Return(__term),
                    ::std::result::Result::Err(__exc) => {
                        ::dreamvm_error::NativeOutcome::Except(::core::convert::Into::into(__exc))
                    }
                }
            }
        }
    } else if typed_return {
        quote! {
            ::dreamvm_error::NativeOutcome::Return(
                ::dreamvm_nif::encode_owned_to_term(#raw_call),
            )
        }
    } else {
        quote! { ::dreamvm_error::NativeOutcome::Return(#raw_call) }
    };

    if wants_process {
        let table_ty = table_type.expect("wants_process implies a table type");
        let caller_ty = caller_type.expect("wants_process implies a caller type");
        let caller = caller_name.expect("wants_process implies caller_name");
        let table = table_name.expect("wants_process implies table_name");
        quote! {
            /// Per-registry shim (generated by `#[bif(wants_process = true)]`).
            ///
            /// Asserts arity, prepares the declared arguments, and calls the
            /// inner function with the same caller / table borrow shape
            /// `PROCESS_BIF_REGISTRY` expects. The caller and table types
            /// are taken verbatim from the user's inner function signature.
            ///
            /// Returns [`NativeOutcome`] directly (the outcome protocol folds
            /// the error path into `Except`). An inner `Result<Term, Exception>`
            /// maps `Ok`->`Return` / `Err`->`Except`; an inner
            /// `Result<NativeOutcome, Exception>` (trapping/HO BIFs) forwards the
            /// `Ok` outcome and maps `Err`->`Except`.
            #[doc(hidden)]
            pub fn #shim_name(
                #caller: #caller_ty,
                args: &[::dreamvm_term::Term],
                #table: #table_ty,
            ) -> ::dreamvm_error::NativeOutcome {
                debug_assert_eq!(
                    args.len(),
                    #arity as usize,
                    "BIF {} called with wrong argument count",
                    stringify!(#shim_name),
                );
                #(#arg_decodes)*
                #inner_call
            }
        }
    } else {
        quote! {
            /// Per-registry shim (generated by `#[bif]`).
            ///
            /// Asserts arity, prepares the declared arguments, and calls the
            /// inner function with the `&[Term] -> NativeOutcome` shape
            /// `BIF_REGISTRY` expects.
            ///
            /// Returns [`NativeOutcome`] directly (the outcome protocol folds
            /// the error path into `Except`). An inner `Result<Term, Exception>`
            /// maps `Ok`->`Return` / `Err`->`Except`; an inner
            /// `Result<NativeOutcome, Exception>` (trapping/HO BIFs) forwards the
            /// `Ok` outcome and maps `Err`->`Except`.
            #[doc(hidden)]
            pub fn #shim_name(
                args: &[::dreamvm_term::Term],
            ) -> ::dreamvm_error::NativeOutcome {
                debug_assert_eq!(
                    args.len(),
                    #arity as usize,
                    "BIF {} called with wrong argument count",
                    stringify!(#shim_name),
                );
                #(#arg_decodes)*
                #inner_call
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Env-holding shim (`wants_env = true`)
//
// The `EnvBifFn` shape: `(&mut dyn EnvOps, &[Term]) -> NativeOutcome`. The
// erased `Env` leads (the interpreter builds it at the dispatch site from the
// executing process + its `ProcessBifCtx`), the Erlang args follow as an owned
// slice -- owned rather than borrowed out of the x-registers because the `Env`
// holds `&mut` of the process the register file lives in.
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_env_shim_fn(
    shim_name: &Ident,
    inner_name: &Ident,
    env_name: &Ident,
    erlang_param_names: &[Ident],
    erlang_param_types: &[&Type],
    arity: u32,
    is_result: bool,
    is_native_outcome: bool,
    typed_return: bool,
) -> TokenStream2 {
    let decode_error = quote! {
        return ::dreamvm_error::NativeOutcome::Except(::core::convert::Into::into(__e));
    };
    let arg_decodes = build_sync_arg_decodes(erlang_param_names, erlang_param_types, &decode_error);
    let raw_call = quote! {
        #inner_name(
            #env_name,
            #( #erlang_param_names, )*
        )
    };
    // The `Err` arm is `.into()`-converted to `Exception`, so any error type
    // that is `Into<Exception>` works, not only `Exception` itself. This is
    // additive: `Exception: Into<Exception>` is the identity conversion, so
    // existing `Result<T, Exception>` bodies are unchanged. It is what lets a
    // Rustler NIF's `Result<T, rustler::Error>` compile against the shim (whose
    // `Error` implements `From<Error> for Exception`).
    let inner_call = if is_native_outcome {
        quote! {
            match #raw_call {
                ::std::result::Result::Ok(__outcome) => __outcome,
                ::std::result::Result::Err(__exc) => {
                    ::dreamvm_error::NativeOutcome::Except(::core::convert::Into::into(__exc))
                }
            }
        }
    } else if is_result {
        if typed_return {
            quote! {
                match #raw_call {
                    ::std::result::Result::Ok(__value) => ::dreamvm_error::NativeOutcome::Return(
                        ::dreamvm_nif::encode_owned_to_term(__value),
                    ),
                    ::std::result::Result::Err(__exc) => {
                        ::dreamvm_error::NativeOutcome::Except(::core::convert::Into::into(__exc))
                    }
                }
            }
        } else {
            quote! {
                match #raw_call {
                    ::std::result::Result::Ok(__term) => ::dreamvm_error::NativeOutcome::Return(__term),
                    ::std::result::Result::Err(__exc) => {
                        ::dreamvm_error::NativeOutcome::Except(::core::convert::Into::into(__exc))
                    }
                }
            }
        }
    } else if typed_return {
        quote! {
            ::dreamvm_error::NativeOutcome::Return(
                ::dreamvm_nif::encode_owned_to_term(#raw_call),
            )
        }
    } else {
        quote! { ::dreamvm_error::NativeOutcome::Return(#raw_call) }
    };

    quote! {
        /// Per-registry shim (generated by `#[bif(wants_env = true)]`).
        ///
        /// Asserts arity, prepares the declared arguments, and calls the inner
        /// function with the `EnvBifFn` shape `ENV_BIF_REGISTRY` expects.
        ///
        /// Returns [`NativeOutcome`] directly (the outcome protocol folds the
        /// error path into `Except`). An inner `Result<Term, Exception>` maps
        /// `Ok`->`Return` / `Err`->`Except`; an inner
        /// `Result<NativeOutcome, Exception>` forwards the `Ok` outcome and
        /// maps `Err`->`Except`.
        #[doc(hidden)]
        pub fn #shim_name(
            #env_name: &mut dyn ::dreamvm_bif_traits::EnvOps,
            args: &[::dreamvm_term::Term],
        ) -> ::dreamvm_error::NativeOutcome {
            debug_assert_eq!(
                args.len(),
                #arity as usize,
                "BIF {} called with wrong argument count",
                stringify!(#shim_name),
            );
            #(#arg_decodes)*
            #inner_call
        }
    }
}

// ---------------------------------------------------------------------------
// Dirty-scheduler shim (`schedule = "dirty_cpu" | "dirty_io"`)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
enum DirtyReturnMode {
    Raw,
    RawResult,
    Typed,
    TypedResult,
}

impl DirtyReturnMode {
    fn new(is_result: bool, typed: bool) -> Self {
        match (is_result, typed) {
            (false, false) => Self::Raw,
            (true, false) => Self::RawResult,
            (false, true) => Self::Typed,
            (true, true) => Self::TypedResult,
        }
    }
}

/// Build the registry shim for a dirty BIF.
///
/// A dirty BIF offloads its body behind a cancellable trap whenever a scheduler
/// slot invokes it. The generated shim:
///
/// 1. Decodes each Erlang argument to its declared owned type via
///    [`dreamvm_nif::Decode`] **on the scheduler thread**, before any thread
///    handoff. A decode failure short-circuits to `error:badarg`. Owned values
///    (`ByteList`, `Bytes`, `String`, `i64`, ...) are `Send + 'static`, so they can cross
///    the thread boundary safely; borrowed parameters are rejected at
///    macro-expansion (they alias the input `Term`'s heap backing and cannot
///    cross threads).
/// 2. Under a scheduler slot (`owning_pid_attribution()` is `Some`): runs the
///    inner function on Tokio's blocking pool when a runtime handle is present,
///    regardless of runtime flavor. Without a runtime it uses the VM's bounded
///    standard-worker fallback. Both paths move the owned args + a
///    [`CancelToken`] clone into the closure and return `NativeOutcome::Trap`.
///    The trap future owns a [`CancelOnDrop`] guard constructed OUTSIDE the
///    async block (captured at creation) so a kill that drops `pending_trap`
///    before the future is ever polled still cancels the token -- the same
///    correctness invariant as `dreamvm-bif-file::trap::trap_io_cancellable`.
///    A Tokio `JoinError` or fallback-task panic surfaces as
///    `error:rust_panic`. Saturated or unavailable fallback admission surfaces
///    as `error:system_limit`.
/// 3. Off the scheduler (unit tests): runs the inner function synchronously with
///    a never-cancelled token and returns its result directly.
///
/// The inner function is `fn(<owned args...>, token: CancelToken) -> R`, where
/// `R` is an owned `Encode` value, raw `Term`, or either form wrapped in
/// `Result<_, Exception>`. Typed values are encoded on the blocking worker,
/// then the resulting term is detached for the scheduler handoff. The consumer
/// crate must depend on `dreamvm-nif`, `dreamvm-resources`, `dreamvm-error`, and
/// `tokio` (the shim references them by absolute paths generated here).
fn build_dirty_shim_fn(
    shim_name: &Ident,
    inner_name: &Ident,
    erlang_param_names: &[Ident],
    erlang_param_types: &[&Type],
    token_name: &Ident,
    arity: u32,
    return_mode: DirtyReturnMode,
) -> TokenStream2 {
    // Typed-arg decode, on the scheduler thread. The `#ty` annotation drives
    // impl selection; `ConvError` folds to `error:badarg` via
    // `From<ConvError> for Exception`. Trait dispatch follows the declared
    // syntax: a reference type (`&[u8]`, `&str`) is the zero-copy borrowed set
    // and decodes via
    // `DecodeRef`; every other type is owned and decodes via `Decode`.
    let arg_decodes: Vec<TokenStream2> = erlang_param_names
        .iter()
        .zip(erlang_param_types.iter())
        .enumerate()
        .map(|(i, (name, ty))| {
            let decode_call = if matches!(ty, Type::Reference(_)) {
                quote! {
                    ::dreamvm_nif::DecodeRef::decode_ref(
                        ::dreamvm_nif::TermRef::new(&args[#i]),
                    )
                }
            } else {
                quote! {
                    ::dreamvm_nif::Decode::decode(
                        ::dreamvm_nif::TermRef::new(&args[#i]),
                    )
                }
            };
            quote! {
                let #name: #ty = match #decode_call {
                    ::std::result::Result::Ok(__v) => __v,
                    ::std::result::Result::Err(__e) => {
                        return ::dreamvm_error::NativeOutcome::Except(
                            ::core::convert::Into::into(__e),
                        );
                    }
                };
            }
        })
        .collect();

    // The inner call in the spawn_blocking closure, normalised to an owned,
    // transferable result. Raw `Term` and `Exception` are process-local and
    // must not become the blocking task's `Send` output.
    let spawn_call = match return_mode {
        DirtyReturnMode::TypedResult => quote! {
                #inner_name( #( #erlang_param_names, )* __closure_token )
                    .map(::dreamvm_nif::encode_owned_to_term)
        },
        DirtyReturnMode::RawResult => {
            quote! { #inner_name( #( #erlang_param_names, )* __closure_token ) }
        }
        DirtyReturnMode::Typed => quote! {
            ::std::result::Result::<::dreamvm_term::Term, ::dreamvm_error::Exception>::Ok(
                ::dreamvm_nif::encode_owned_to_term(
                    #inner_name( #( #erlang_param_names, )* __closure_token )
                )
            )
        },
        DirtyReturnMode::Raw => quote! {
            ::std::result::Result::<::dreamvm_term::Term, ::dreamvm_error::Exception>::Ok(
                #inner_name( #( #erlang_param_names, )* __closure_token )
            )
        },
    };

    // The synchronous (off-scheduler) inner call, folded to `NativeOutcome`.
    let sync_outcome = match return_mode {
        DirtyReturnMode::TypedResult => quote! {
            match #inner_name( #( #erlang_param_names, )* #token_name ) {
                ::std::result::Result::Ok(__value) => ::dreamvm_error::NativeOutcome::Return(
                    ::dreamvm_nif::encode_owned_to_term(__value),
                ),
                ::std::result::Result::Err(__exc) => ::dreamvm_error::NativeOutcome::Except(__exc),
            }
        },
        DirtyReturnMode::RawResult => quote! {
            match #inner_name( #( #erlang_param_names, )* #token_name ) {
                ::std::result::Result::Ok(__term) => ::dreamvm_error::NativeOutcome::Return(__term),
                ::std::result::Result::Err(__exc) => ::dreamvm_error::NativeOutcome::Except(__exc),
            }
        },
        DirtyReturnMode::Typed => quote! {
            ::dreamvm_error::NativeOutcome::Return(
                ::dreamvm_nif::encode_owned_to_term(
                    #inner_name( #( #erlang_param_names, )* #token_name )
                )
            )
        },
        DirtyReturnMode::Raw => quote! {
            ::dreamvm_error::NativeOutcome::Return(
                #inner_name( #( #erlang_param_names, )* #token_name )
            )
        },
    };

    // `error:rust_panic` for a panicking dirty closure (surfaced via Tokio's
    // JoinError or the fallback task result), mirroring the pool wrapper's
    // panic isolation. Inline: proc-macro crates cannot export runtime helpers.
    let rust_panic_exc = quote! {
        {
            use ::std::sync::OnceLock;
            static RUST_PANIC_ATOM: OnceLock<::erly_symbols::Atom> = OnceLock::new();
            let __atom = RUST_PANIC_ATOM
                .get_or_init(|| {
                    ::erly_symbols::Atom::from_utf8(b"rust_panic")
                        .expect("rust_panic is a valid ASCII atom")
                })
                .clone();
            ::dreamvm_error::Exception::error(::dreamvm_term::Term::atom(__atom))
        }
    };

    quote! {
        /// Per-registry shim (generated by `#[bif(schedule = "dirty_*")]`).
        ///
        /// Decodes owned arguments, then either offloads to a worker behind a
        /// cancellable [`NativeOutcome::Trap`] (under a scheduler slot) or runs
        /// synchronously (off-slot). See `build_dirty_shim_fn`.
        #[doc(hidden)]
        pub fn #shim_name(
            args: &[::dreamvm_term::Term],
        ) -> ::dreamvm_error::NativeOutcome {
            debug_assert_eq!(
                args.len(),
                #arity as usize,
                "dirty BIF {} called with wrong argument count",
                stringify!(#shim_name),
            );

            #(#arg_decodes)*

            // A scheduler slot must never run an attributed dirty body inline.
            // Tokio supplies its blocking pool for either runtime flavor. The
            // no-runtime scheduler drive uses a bounded standard-worker pool
            // whose completion Future needs no reactor. An
            // off-slot direct wrapper call remains synchronous because no
            // scheduler exists to retain and resume a trap.
            if ::dreamvm_resources::async_bif::owning_pid_attribution().is_some() {
                let __blocking_pool = ::dreamvm_resources::blocking_pool::current();
                let __token = ::dreamvm_resources::cancel::CancelToken::new();
                let __closure_token = __token.clone();
                let __worker_token = __token.clone();
                // Guard OUTSIDE every async block: captured at future creation,
                // so a kill that drops the trap before it is ever polled still
                // cancels the token.
                let __guard = ::dreamvm_resources::cancel::CancelOnDrop::new(__token);
                let __work = move || {
                    #spawn_call
                        .map(|__term| ::dreamvm_term::OffHeapTerm::detach(&__term))
                        .map_err(::dreamvm_error::OffHeapException::detach)
                };
                let __completion: ::std::pin::Pin<
                    ::std::boxed::Box<
                        dyn ::std::future::Future<
                                Output = ::std::result::Result<
                                    ::std::result::Result<
                                        ::dreamvm_term::OffHeapTerm,
                                        ::dreamvm_error::OffHeapException,
                                    >,
                                    (),
                                >,
                            > + ::core::marker::Send
                            + 'static,
                    >,
                > = match ::tokio::runtime::Handle::try_current() {
                    ::std::result::Result::Ok(__handle) => {
                        let __join_handle = __handle.spawn_blocking(move || {
                            ::dreamvm_resources::blocking_pool::run_tracked(
                                __blocking_pool.as_deref(),
                                __work,
                            )
                        });
                        ::std::boxed::Box::pin(async move {
                            // VM trap futures are manually polled from the
                            // scheduler's synchronous drive. Disable Tokio's
                            // cooperative budget for this leaf future so a
                            // ready completion cannot be throttled until an
                            // outer runtime task yields.
                            ::tokio::task::unconstrained(__join_handle)
                                .await
                                .map_err(|_| ())
                        })
                    }
                    ::std::result::Result::Err(_) => {
                        let __task = match ::dreamvm_resources::blocking_pool::spawn_fallback(
                            __blocking_pool.as_deref(),
                            __worker_token,
                            __work,
                        ) {
                            ::std::result::Result::Ok(__task) => __task,
                            ::std::result::Result::Err(_) => {
                                return ::dreamvm_error::NativeOutcome::Except(
                                    ::dreamvm_error::Exception::system_limit(),
                                );
                            }
                        };
                        ::std::boxed::Box::pin(async move {
                            __task.await.map_err(|_| ())
                        })
                    }
                };
                let __trap: ::std::pin::Pin<
                    ::std::boxed::Box<
                        dyn ::std::future::Future<
                                Output = ::std::result::Result<
                                    ::dreamvm_term::Term,
                                    ::dreamvm_error::Exception,
                                >,
                            > + ::core::marker::Send
                            + 'static,
                    >,
                > = ::std::boxed::Box::pin(async move {
                    let _guard = __guard;
                    match __completion.await {
                        ::std::result::Result::Ok(::std::result::Result::Ok(__term)) => {
                            ::std::result::Result::Ok(__term.into_term())
                        }
                        ::std::result::Result::Ok(::std::result::Result::Err(__exc)) => {
                            ::std::result::Result::Err(__exc.into_exception())
                        }
                        ::std::result::Result::Err(_) => {
                            ::std::result::Result::Err(#rust_panic_exc)
                        }
                    }
                });
                ::dreamvm_error::NativeOutcome::Trap(__trap)
            } else {
                let #token_name = ::dreamvm_resources::cancel::CancelToken::never();
                #sync_outcome
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Cost function
// ---------------------------------------------------------------------------

fn build_cost_fn(
    cost_fn_name: &Ident,
    param_names: &[Ident],
    cost: &CostExpr,
) -> syn::Result<TokenStream2> {
    // Prefix each parameter name with `_` to suppress unused-variable warnings
    // in the common case where cost is a literal and the params are not
    // referenced in the body.
    let params: Vec<TokenStream2> = param_names
        .iter()
        .map(|name| {
            let prefixed = format_ident!("_{}", name);
            quote! { #prefixed: &::dreamvm_term::Term }
        })
        .collect();

    let body = cost.to_token_stream(param_names)?;

    Ok(quote! {
        #[doc(hidden)]
        #[inline]
        fn #cost_fn_name(#(#params),*) -> u32 {
            #body
        }
    })
}

// ---------------------------------------------------------------------------
// Wrapper function
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_wrapper_fn(
    wrapper_name: &Ident,
    inner_name: &Ident,
    cost_fn_name: &Ident,
    param_names: &[Ident],
    param_types: &[&Type],
    arity: u32,
    is_result: bool,
    typed_return: bool,
) -> TokenStream2 {
    let decode_error = quote! {
        process.set_exception(::core::convert::Into::into(__e));
        return ::dreamvm_term::Term::NON_VALUE;
    };
    let arg_decodes = build_sync_arg_decodes(param_names, param_types, &decode_error);
    let cost_args: Vec<TokenStream2> = (0..arity as usize)
        .map(|index| quote! { &args[#index] })
        .collect();

    // Panic-to-exception conversion, emitted inline.
    //
    // Rationale for inline vs helper call: proc-macro crates cannot export
    // runtime types or functions. The generated code runs in the consumer
    // crate's context which has the runtime deps. Emitting inline keeps the
    // macro crate dep-free.
    //
    // Reason shape: fixed atom `rust_panic`. Using a OnceLock-cached atom
    // avoids repeated allocation without requiring a static atom constructor.
    //
    // `erly_symbols::Atom::from_utf8` takes `&[u8]`; "rust_panic" is ASCII
    // so this never fails.
    let panic_to_exc = quote! {
        {
            use ::std::sync::OnceLock;
            static RUST_PANIC_ATOM: OnceLock<::erly_symbols::Atom> = OnceLock::new();
            let __atom = RUST_PANIC_ATOM.get_or_init(|| {
                ::erly_symbols::Atom::from_utf8(b"rust_panic")
                    .expect("rust_panic is a valid ASCII atom")
            }).clone();
            ::dreamvm_error::Exception::error(
                ::dreamvm_term::Term::atom(__atom)
            )
        }
    };

    let call_and_convert = if is_result {
        let call = if typed_return {
            quote! {
                #inner_name(#(#param_names),*)
                    .map(::dreamvm_nif::encode_owned_to_term)
            }
        } else {
            quote! { #inner_name(#(#param_names),*) }
        };
        quote! {
            let __result = ::std::panic::catch_unwind(
                ::std::panic::AssertUnwindSafe(|| #call)
            );
            match __result {
                Ok(Ok(__term)) => __term,
                Ok(Err(exc)) => {
                    process.set_exception(exc);
                    ::dreamvm_term::Term::NON_VALUE
                }
                Err(_payload) => {
                    process.set_exception(#panic_to_exc);
                    ::dreamvm_term::Term::NON_VALUE
                }
            }
        }
    } else {
        let call = if typed_return {
            quote! {
                ::dreamvm_nif::encode_owned_to_term(#inner_name(#(#param_names),*))
            }
        } else {
            quote! { #inner_name(#(#param_names),*) }
        };
        quote! {
            let __result = ::std::panic::catch_unwind(
                ::std::panic::AssertUnwindSafe(|| #call)
            );
            match __result {
                Ok(__term) => __term,
                Err(_payload) => {
                    process.set_exception(#panic_to_exc);
                    ::dreamvm_term::Term::NON_VALUE
                }
            }
        }
    };

    quote! {
        /// Per-pool monomorphized BIF wrapper (generated by `#[bif]`).
        ///
        /// Extracts arguments from `args`, applies reduction cost scaled per
        /// `P::COST_MULTIPLIER_NUMERATOR / P::COST_MULTIPLIER_DENOMINATOR`,
        /// calls the inner function, isolates panics, and returns
        /// `Term::NON_VALUE` with the exception recorded on `process` if
        /// the inner function raises or panics.
        ///
        /// `P` must implement `::dreamvm_bif_traits::SchedulingPolicy`;
        /// `Proc` must implement `::dreamvm_bif_traits::BifProcess`.
        /// `dreamvm-interp::ProcessImpl<P>` satisfies both via blanket impls.
        #[doc(hidden)]
        #[inline]
        pub fn #wrapper_name<P, Proc>(
            process: &mut Proc,
            args: &[::dreamvm_term::Term],
        ) -> ::dreamvm_term::Term
        where
            P: ::dreamvm_bif_traits::SchedulingPolicy,
            Proc: ::dreamvm_bif_traits::BifProcess,
        {
            debug_assert_eq!(
                args.len(),
                #arity as usize,
                "BIF {} called with wrong argument count",
                stringify!(#wrapper_name),
            );
            let __raw_cost: u32 = #cost_fn_name(#(#cost_args),*);
            // Scale the raw cost by the pool's multiplier constants. For
            // LatencyPolicy (1/1) this folds to a no-op; for ThroughputPolicy
            // (1/10) the division reduces yield frequency. checked_div guards
            // CooperativePolicy (DENOMINATOR = 1, NUMERATOR = 0) which
            // evaluates to 0 via saturating_mul, not a divide-by-zero.
            let __cost: u32 = __raw_cost
                .saturating_mul(P::COST_MULTIPLIER_NUMERATOR)
                .checked_div(P::COST_MULTIPLIER_DENOMINATOR)
                .unwrap_or(0);
            process.charge_reductions(__cost);

            #(#arg_decodes)*
            #call_and_convert
        }
    }
}

// ---------------------------------------------------------------------------
// Process-aware wrapper function (`wants_process = true`)
// ---------------------------------------------------------------------------

/// Build the wrapper for a BIF that needs access to the calling process and
/// the process table.
///
/// The generated signature is:
/// ```text
/// pub fn bif_foo_bif<P, Proc>(
///     process: &mut Proc,
///     caller: &::dreamvm_term::Pid,
///     table: &mut <user_table_type>,
///     args: &[::dreamvm_term::Term],
/// ) -> ::dreamvm_term::Term
/// where
///     P: ::dreamvm_bif_traits::SchedulingPolicy,
///     Proc: ::dreamvm_bif_traits::BifProcess,
/// ```
///
/// `table_type` is the concrete type extracted from the user's last
/// parameter. Using a concrete type avoids the `ProcTable: ?Sized` generic
/// that would prevent the inner function (which uses the concrete type) from
/// being called -- Rust cannot unify a generic `ProcTable` at the wrapper's
/// call boundary with a concrete type in the inner function's signature. The
/// concrete type is typically `dreamvm_process::ProcessTable`; a stub concrete
/// type is useful in compile-pass tests.
///
/// This also avoids introducing a `dreamvm-process` dependency into
/// `dreamvm-bif-traits` (layer 5; `dreamvm-process` is layer 6): the macro
/// emits the type name as a token, not as a trait bound, so no import is
/// needed in the traits crate.
///
/// The inner function is called with `(caller, arg0, ..., argN, table)`. The
/// Erlang arguments come from `args[0..arity]`; `caller` and `table` pass
/// through from the wrapper's own parameters.
#[allow(clippy::too_many_arguments)]
fn build_process_wrapper_fn(
    wrapper_name: &Ident,
    inner_name: &Ident,
    cost_fn_name: &Ident,
    caller_name: &Ident,
    erlang_param_names: &[Ident],
    erlang_param_types: &[&Type],
    table_name: &Ident,
    table_type: &Type,
    arity: u32,
    is_result: bool,
    typed_return: bool,
) -> TokenStream2 {
    let decode_error = quote! {
        process.set_exception(::core::convert::Into::into(__e));
        return ::dreamvm_term::Term::NON_VALUE;
    };
    let arg_decodes = build_sync_arg_decodes(erlang_param_names, erlang_param_types, &decode_error);
    let cost_args: Vec<TokenStream2> = (0..arity as usize)
        .map(|index| quote! { &args[#index] })
        .collect();

    // Inline panic-to-exception conversion (same as the normal wrapper).
    let panic_to_exc = quote! {
        {
            use ::std::sync::OnceLock;
            static RUST_PANIC_ATOM: OnceLock<::erly_symbols::Atom> = OnceLock::new();
            let __atom = RUST_PANIC_ATOM.get_or_init(|| {
                ::erly_symbols::Atom::from_utf8(b"rust_panic")
                    .expect("rust_panic is a valid ASCII atom")
            }).clone();
            ::dreamvm_error::Exception::error(
                ::dreamvm_term::Term::atom(__atom)
            )
        }
    };

    // The inner function call includes caller and table alongside Erlang args.
    // Signature: fn bif_foo_inner(caller, arg0, ..., argN, table) -> ...
    let inner_call_args = {
        let mut v: Vec<TokenStream2> = Vec::new();
        v.push(quote! { #caller_name });
        for name in erlang_param_names {
            v.push(quote! { #name });
        }
        v.push(quote! { #table_name });
        v
    };

    let call_and_convert = if is_result {
        let call = if typed_return {
            quote! {
                #inner_name(#(#inner_call_args),*)
                    .map(::dreamvm_nif::encode_owned_to_term)
            }
        } else {
            quote! { #inner_name(#(#inner_call_args),*) }
        };
        quote! {
            let __result = ::std::panic::catch_unwind(
                ::std::panic::AssertUnwindSafe(|| #call)
            );
            match __result {
                Ok(Ok(__term)) => __term,
                Ok(Err(exc)) => {
                    process.set_exception(exc);
                    ::dreamvm_term::Term::NON_VALUE
                }
                Err(_payload) => {
                    process.set_exception(#panic_to_exc);
                    ::dreamvm_term::Term::NON_VALUE
                }
            }
        }
    } else {
        let call = if typed_return {
            quote! {
                ::dreamvm_nif::encode_owned_to_term(#inner_name(#(#inner_call_args),*))
            }
        } else {
            quote! { #inner_name(#(#inner_call_args),*) }
        };
        quote! {
            let __result = ::std::panic::catch_unwind(
                ::std::panic::AssertUnwindSafe(|| #call)
            );
            match __result {
                Ok(__term) => __term,
                Err(_payload) => {
                    process.set_exception(#panic_to_exc);
                    ::dreamvm_term::Term::NON_VALUE
                }
            }
        }
    };

    quote! {
        /// Per-pool monomorphized process-aware BIF wrapper (generated by `#[bif(wants_process = true)]`).
        ///
        /// Extracts Erlang arguments from `args`, applies reduction cost, passes
        /// `caller` and `table` through to the inner function, isolates panics,
        /// and returns `Term::NON_VALUE` with the exception recorded on `process`
        /// if the inner function raises or panics.
        ///
        /// `P: SchedulingPolicy`, `Proc: BifProcess` are from `dreamvm-bif-traits`.
        /// The `table` parameter type matches the user's declared last-parameter
        /// type exactly (concrete, not generic), so the call to the inner function
        /// type-checks without a generic `ProcTable` parameter on the wrapper.
        #[doc(hidden)]
        #[inline]
        pub fn #wrapper_name<P, Proc>(
            process: &mut Proc,
            #caller_name: &::dreamvm_term::Pid,
            #table_name: #table_type,
            args: &[::dreamvm_term::Term],
        ) -> ::dreamvm_term::Term
        where
            P: ::dreamvm_bif_traits::SchedulingPolicy,
            Proc: ::dreamvm_bif_traits::BifProcess,
        {
            debug_assert_eq!(
                args.len(),
                #arity as usize,
                "process-aware BIF {} called with wrong argument count",
                stringify!(#wrapper_name),
            );
            let __raw_cost: u32 = #cost_fn_name(#(#cost_args),*);
            let __cost: u32 = __raw_cost
                .saturating_mul(P::COST_MULTIPLIER_NUMERATOR)
                .checked_div(P::COST_MULTIPLIER_DENOMINATOR)
                .unwrap_or(0);
            process.charge_reductions(__cost);

            #(#arg_decodes)*
            #call_and_convert
        }
    }
}

// ---------------------------------------------------------------------------
// Return type introspection
// ---------------------------------------------------------------------------

/// Return the value produced on the success path.
///
/// For `Result<T, E>` this is `T`; for a bare return it is that type. An
/// omitted return type is `None` and uses the unit codec.
fn return_value_type(ret: &ReturnType) -> Option<&Type> {
    let ReturnType::Type(_, ty) = ret else {
        return None;
    };
    let Type::Path(path) = ty.as_ref() else {
        return Some(ty);
    };
    let Some(segment) = path.path.segments.last() else {
        return Some(ty);
    };
    if segment.ident != "Result" {
        return Some(ty);
    }
    let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
        return Some(ty);
    };
    arguments.args.iter().find_map(|argument| match argument {
        syn::GenericArgument::Type(ty) => Some(ty),
        _ => None,
    })
}

fn contains_vec_u8(ty: &Type) -> bool {
    struct Visitor(bool);

    impl<'ast> Visit<'ast> for Visitor {
        fn visit_type_path(&mut self, path: &'ast syn::TypePath) {
            if is_vec_u8(path) {
                self.0 = true;
            } else {
                syn::visit::visit_type_path(self, path);
            }
        }
    }

    let mut visitor = Visitor(false);
    visitor.visit_type(ty);
    visitor.0
}

fn is_vec_u8(path: &syn::TypePath) -> bool {
    if path.qself.is_some() {
        return false;
    }

    let segments = &path.path.segments;
    let is_standard_vec = match segments.len() {
        1 => segments[0].ident == "Vec",
        3 => {
            (segments[0].ident == "std" || segments[0].ident == "alloc")
                && segments[1].ident == "vec"
                && segments[2].ident == "Vec"
        }
        _ => false,
    };
    if !is_standard_vec {
        return false;
    }

    let Some(vec) = segments.last() else {
        return false;
    };
    let syn::PathArguments::AngleBracketed(arguments) = &vec.arguments else {
        return false;
    };
    let Some(syn::GenericArgument::Type(Type::Path(element))) = arguments.args.first() else {
        return false;
    };
    element.qself.is_none()
        && element.path.segments.len() == 1
        && element.path.segments[0].ident == "u8"
}

/// Whether a declared type is the raw VM `Term` escape hatch.
///
/// The macro runs before type resolution, so the final path segment is the
/// strongest information available. This accepts `Term`,
/// `dreamvm_term::Term`, and the SDK prelude's `Term` uniformly.
fn is_raw_term_type(ty: &Type) -> bool {
    match ty {
        Type::Path(path) => path
            .path
            .segments
            .last()
            .is_some_and(|segment| segment.ident == "Term"),
        Type::Group(group) => is_raw_term_type(&group.elem),
        Type::Paren(paren) => is_raw_term_type(&paren.elem),
        _ => false,
    }
}

/// Whether a typed BIF argument visibly borrows from its input term.
///
/// Proc macros run before type resolution. References are intrinsically
/// borrowed; `TermRef` is recognized by its final path segment; other path
/// types opt into borrowed lowering by showing a non-`'static` lifetime
/// argument, as in `protocol::Header<'_>`. Qualified and renamed paths work
/// because the decision does not depend on their leading segments.
fn is_borrowed_bif_arg_type(ty: &Type) -> bool {
    match ty {
        Type::Reference(_) => true,
        Type::Path(path) => {
            path.path
                .segments
                .last()
                .is_some_and(|segment| segment.ident == "TermRef")
                || path.path.segments.iter().any(|segment| {
                    let syn::PathArguments::AngleBracketed(arguments) = &segment.arguments else {
                        return false;
                    };
                    arguments.args.iter().any(|argument| {
                        matches!(
                            argument,
                            syn::GenericArgument::Lifetime(lifetime)
                                if lifetime.ident != "static"
                        )
                    })
                })
        }
        Type::Group(group) => is_borrowed_bif_arg_type(&group.elem),
        Type::Paren(paren) => is_borrowed_bif_arg_type(&paren.elem),
        _ => false,
    }
}

/// Returns `true` if the return type is `Result<_, _>`.
///
/// Heuristic: outermost path segment named `Result`. If the user writes a
/// non-`Result` / non-`Term` return type, the generated code fails to
/// compile with a type error on the inner function call -- the right place.
fn is_result_return(ret: &ReturnType) -> bool {
    match ret {
        ReturnType::Default => false,
        ReturnType::Type(_, ty) => match ty.as_ref() {
            Type::Path(tp) => tp
                .path
                .segments
                .last()
                .map(|seg| seg.ident == "Result")
                .unwrap_or(false),
            _ => false,
        },
    }
}

/// Returns `true` if the return type is `Result<NativeOutcome, _>`.
///
/// Heuristic: checks that the outermost path segment is `Result` and the
/// first generic argument's path ends with `NativeOutcome`. This identifies
/// inner functions that already produce the full outcome (including `Trap`),
/// so the shim does not wrap them as a plain returned term.
fn is_native_outcome_result(ret: &ReturnType) -> bool {
    use syn::PathArguments;
    let ReturnType::Type(_, ty) = ret else {
        return false;
    };
    let Type::Path(tp) = ty.as_ref() else {
        return false;
    };
    let Some(last_seg) = tp.path.segments.last() else {
        return false;
    };
    if last_seg.ident != "Result" {
        return false;
    }
    let PathArguments::AngleBracketed(ab) = &last_seg.arguments else {
        return false;
    };
    // First generic argument must be a path ending in `NativeOutcome`.
    let Some(first_arg) = ab.args.first() else {
        return false;
    };
    let syn::GenericArgument::Type(first_ty) = first_arg else {
        return false;
    };
    let Type::Path(first_tp) = first_ty else {
        return false;
    };
    first_tp
        .path
        .segments
        .last()
        .map(|seg| seg.ident == "NativeOutcome")
        .unwrap_or(false)
}
