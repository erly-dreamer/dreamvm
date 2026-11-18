//! Declare a lexical Rust callback callable from BEAM code.
//!
//! `#[bif]` registers a `NativeCall` and `BifArgs` callback returning
//! `NativeOutcome`. Declare the BEAM arity explicitly: the Rust parameters
//! describe the callback context, rather than repeating BEAM arguments.
//!
//! ```ignore
//! use dreamvm_native::bif::{bif, BifArgs, NativeCall, NativeOutcome};
//!
//! #[bif(module = "Elixir.Example.Native", arity = 1)]
//! fn identity<'call>(
//!     call: &mut NativeCall<'call>,
//!     args: BifArgs<'call>,
//! ) -> NativeOutcome<'call> {
//!     call.return_argument(args, 0).expect("declared argument exists")
//! }
//! ```
//!
//! The runtime owns reduction accounting and panic isolation. The callback
//! works within its lexical argument and result arena; retained values cross
//! an explicit ownership boundary. Application crates use `dreamvm-native`,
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

mod cost;
mod module;

use cost::CostExpr;

/// The reduction cost a `#[bif]` charges when the site omits `cost = ...`.
///
/// One reduction, the same baseline a trivial call step costs, so an
/// un-calibrated BIF is charged as a single unit of work rather than free.
/// A defaulted cost is eligible for a calibration overlay; an explicit
/// `cost =` at the site is authoritative and opts out of both the default and
/// the overlay. The provenance field that records this is
/// `DeclaredBifCostProvenance` on the registration.
const DEFAULT_BIF_COST: u32 = 1;

/// The crate-root const the statement form of `bif_module!` defines and a
/// module-less `#[bif]` defaults to. A one-module-per-crate convention (the
/// native twin of the Rustler shim's `__DREAM_RUSTLER_MODULE`): the name is
/// fixed so `#[bif]` bakes `module = crate::__BIF_MODULE` at its own expansion
/// without reading the sibling statement, sidestepping proc-macro attribute
/// isolation the same way the shim does.
pub(crate) const NATIVE_BIF_MODULE_CONST: &str = "__BIF_MODULE";

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// Register a lexical `NativeCall`/`BifArgs` callback returning `NativeOutcome`.
///
/// `arity = N` is required. `module` is a BEAM module literal or constant path;
/// when omitted it resolves to `crate::__BIF_MODULE` from `bif_module!`.
/// `name` defaults to the Rust function name. `cost` defaults to one reduction
/// and accepts a literal, a `u32` constant path, or a quoted expression using
/// `len(argN)` and saturating arithmetic.
///
/// `capability` applies to stateless callbacks. Private NIF visibility applies
/// to either lexical callback signature.
/// `wants_process = true` selects the internal caller/lexical-call/process
/// context signature. Dirty scheduling is accepted only for generated Rustler
/// process callbacks whose runtime settles the owned worker handoff.
/// `charge_owner` records the descriptor, body, continuation, or intercept
/// accounting owner without changing dispatch behavior.
///
/// Application crates import this macro and callback types from
/// `dreamvm-native`; generated paths preserve Cargo dependency renames.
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
/// `bif_module!` is a *pre-processor*, not a second BIF surface: it stamps the
/// header's `module` onto each contained `#[bif]` attribute that does not
/// already carry one, then re-emits the items for the ordinary `#[bif]`
/// attribute macro to expand. `#[bif]` is the canonical BIF surface; this
/// construct only removes the per-function repetition of the module string. A
/// function without a `#[bif]` attribute stays an ordinary function. The block
/// never turns a bare `fn` into a BIF, so the BEAM surface stays auditable at
/// a glance.
///
/// ```ignore
/// bif_module! {
///     module: "Elixir.MyApp.Native",
///
///     #[bif(arity = 1)]
///     fn identity<'call>(
///         call: &mut NativeCall<'call>, args: BifArgs<'call>,
///     ) -> NativeOutcome<'call> {
///         call.return_argument(args, 0).expect("declared argument exists")
///     }
/// }
/// ```
///
/// An explicit per-fn key overrides the header for that function, so a mixed-
/// module group writes the exception on the outlier (`#[bif(module = "...")]`)
/// and hoists the rest.
///
/// ## Header keys
///
/// The header is a leading run of `key: "value",` pairs (`key = "value",` is
/// accepted too). Two keys exist:
///
/// - `module: "<erlang-module>"` (required): stamped onto every contained
///   `#[bif]` that does not carry its own `module`.
/// - `capability: "<tag>"` (optional): stamped as `capability = "<tag>"` onto
///   the same functions, gating them on a VM construction-time capability tag.
///
/// Any other key is a compile error.
///
/// ```ignore
/// bif_module! {
///     module: "dreamvm_test",
///     capability: "clock",
///
///     #[bif]
///     fn freeze_time(millis: i64) { /* ... */ }
/// }
/// ```
///
/// ## Statement form (one-module-per-crate)
///
/// For the common single-module crate, a name-only statement is terser and lets
/// the functions stay flat at top level, character-identical to a Rustler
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
    match crate_name("dreamvm-bif-traits") {
        Ok(FoundCrate::Itself) => return stream,
        Ok(FoundCrate::Name(traits_name)) => {
            if crate_name("dreamvm-core-bif").is_ok() {
                return stream;
            }
            let traits_ident = Ident::new(&traits_name, Span::call_site());
            return rewrite_core_bif_through_traits(stream, &traits_ident);
        }
        Err(_) => {}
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

fn rewrite_core_bif_through_traits(stream: TokenStream2, traits_ident: &Ident) -> TokenStream2 {
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    let mut rewritten = TokenStream2::new();
    let mut index = 0;

    while index < tokens.len() {
        if let Some(TokenTree::Ident(name)) = tokens.get(index + 2)
            && is_colon(tokens.get(index))
            && is_colon(tokens.get(index + 1))
            && name == "dreamvm_core_bif"
        {
            let alias = Ident::new("core_bif", name.span());
            rewritten.extend(quote! { ::#traits_ident::#alias });
            index += 3;
            continue;
        }

        match &tokens[index] {
            TokenTree::Group(group) => {
                let mut replacement = Group::new(
                    group.delimiter(),
                    rewrite_core_bif_through_traits(group.stream(), traits_ident),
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
        "dreamvm_bif_erlang" => Some("bif_erlang"),
        "dreamvm_bif_traits" => Some("bif_traits"),
        "dreamvm_core_bif" => Some("core_bif"),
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
            fn generated<'call>(args: ::dreamvm_bif_traits::BifArgs<'call>) -> ::dreamvm_bif_traits::NativeOutcome<'call> {
                let _ = (
                    ::tokio::runtime::Handle::current(),
                    ::std::time::Duration::ZERO,
                    ::dreamvm_bif_erlang::BIF_REGISTRY.len(),
                );
                ::inventory::submit! { ::dreamvm_bif_traits::BifRegistration }
                ::inventory::submit! { ::dreamvm_core_bif::CoreBifRegistration }
            }
        };

        let output =
            rewrite_runtime_paths(input, &Ident::new("sdk", Span::call_site())).to_string();

        assert!(output.contains(":: sdk :: __private :: bif_traits :: BifArgs"));
        assert!(output.contains(":: sdk :: __private :: bif_traits :: NativeOutcome"));
        assert!(output.contains(":: sdk :: __private :: tokio :: runtime"));
        assert!(output.contains(":: sdk :: __private :: inventory :: submit"));
        assert!(output.contains(":: sdk :: __private :: bif_traits :: BifRegistration"));
        assert!(output.contains(":: sdk :: __private :: core_bif :: CoreBifRegistration"));
        assert!(output.contains(":: sdk :: __private :: bif_erlang :: BIF_REGISTRY"));
        assert!(output.contains(":: std :: time :: Duration"));
    }

    #[test]
    fn rewrites_core_bif_through_bif_traits_when_not_direct_dep() {
        let input = quote! {
            ::inventory::submit! { ::dreamvm_core_bif::CoreBifRegistration }
        };
        let output = rewrite_core_bif_through_traits(
            input,
            &Ident::new("dreamvm_bif_traits", Span::call_site()),
        )
        .to_string();
        assert!(output.contains(":: dreamvm_bif_traits :: core_bif :: CoreBifRegistration"));
    }
}

#[cfg(test)]
mod selected_generation_tests {
    use super::*;

    fn expand(attr: TokenStream2, item: ItemFn) -> String {
        expand_bif(attr, item)
            .expect("selected test declaration expands")
            .to_string()
    }

    #[test]
    fn owning_term_signature_is_rejected() {
        let error = expand_bif(
            quote! { module = "erlang", arity = 1 },
            syn::parse_quote! { fn old(value: ::dreamvm_term::OwnedTerm) -> ::dreamvm_term::OwnedTerm { value } },
        ).expect_err("owning callback is retired");
        assert!(
            error
                .to_string()
                .contains("requires a lexical NativeCall/BifArgs callback")
        );
    }

    #[test]
    fn selected_process_signature_emits_only_the_lexical_registration() {
        let output = expand(
            quote! {
                module = "erlang",
                name = "node",
                arity = 0,
                cost = 1,
                wants_process = true
            },
            syn::parse_quote! {
                fn selected_node<'call>(
                    caller: &::dreamvm_term::Pid,
                    call: &mut ::dreamvm_bif_traits::NativeCall<'call>,
                    args: ::dreamvm_bif_traits::BifArgs<'call>,
                    process: &mut ::dreamvm_process::ProcessBifContext<'_>,
                ) -> ::dreamvm_bif_traits::NativeOutcome<'call> {
                    let _ = (caller, process);
                    call.return_argument(args, 0).expect("test body is not called")
                }
            },
        );

        assert!(output.contains("__dreamvm_selected_process_bif"));
        assert!(output.contains(":: dreamvm_process :: ProcessBifRegistration"));
        assert!(output.contains("args . len () , 0u32 as usize"));
        assert!(output.contains("ProcessBifContext"));
        assert!(!output.contains("SelectedProcessBifRegistration"));
        assert!(!output.contains("args : & [:: dreamvm_term :: Term]"));
    }

    #[test]
    fn canonical_selected_body_uses_declared_beam_arity() {
        let output = expand(
            quote! { module = "erlang", arity = 3 },
            syn::parse_quote! {
                fn selected_probe<'call>(
                    call: &mut ::dreamvm_bif_traits::NativeCall<'call>,
                    args: ::dreamvm_bif_traits::BifArgs<'call>,
                ) -> ::dreamvm_bif_traits::NativeOutcome<'call> {
                    call.return_argument(args, 0).expect("reserved return installs")
                }
            },
        );

        assert!(output.contains("args . len () , 3u32 as usize"));
        assert!(!output.contains(":: dreamvm_error :: BifRegistration"));
        assert!(output.contains(":: dreamvm_bif_traits :: BifRegistration"));
        assert!(!output.contains("args : & [:: dreamvm_term :: Term]"));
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
                    call.return_argument(args, 0)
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
                    call.ok_nil()
                }
            },
        );
        assert!(proc_bif.contains(":: dreamvm_core_bif :: CoreBifRegistration"));
        assert!(proc_bif.contains("CompatV1BifKind :: Process (compat_node_inner)"));
    }

    #[test]
    fn dirty_rows_fail_closed_at_the_selected_pole() {
        let error = expand_bif(
            quote! { module = "erlang", arity = 1, schedule = "dirty_cpu" },
            syn::parse_quote! {
                fn dirty_probe<'call>(
                    _call: &mut ::dreamvm_bif_traits::NativeCall<'call>,
                    _args: ::dreamvm_bif_traits::BifArgs<'call>,
                ) -> ::dreamvm_bif_traits::NativeOutcome<'call> { unreachable!() }
            },
        )
        .expect_err("native dirty callback has no worker authority");
        assert!(
            error
                .to_string()
                .contains("dirty scheduling requires a generated Rustler process callback")
        );
    }

    #[test]
    fn selected_signature_requires_explicit_beam_arity() {
        let error = expand_bif(
            quote! { module = "erlang" },
            syn::parse_quote! {
                fn selected_probe<'call>(
                    _call: &mut ::dreamvm_bif_traits::NativeCall<'call>,
                    _args: ::dreamvm_bif_traits::BifArgs<'call>,
                ) -> ::dreamvm_bif_traits::NativeOutcome<'call> {
                    unreachable!()
                }
            },
        )
        .expect_err("selected signature cannot imply BEAM arity");

        assert!(
            error
                .to_string()
                .contains("requires an explicit BEAM `arity = N`")
        );
    }
}

// ---------------------------------------------------------------------------
// Attribute parsing
// ---------------------------------------------------------------------------

struct BifArgs {
    /// The BEAM module name. Usually a string literal (`module = "erlang"`);
    /// a const-path (`module = crate::SOME_MODULE`) is accepted for the same
    /// reason `cost` accepts one, a value bound once elsewhere. The Rustler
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
    /// [`DeclaredBifCostProvenance`], the seam a cost-calibration overlay reads: an explicit
    /// cost is authoritative, a defaulted one is eligible for overlay. `false`
    /// means `cost` is the macro's fallback constant, not an authored value.
    cost_explicit: bool,
    /// Source-level cost shape and spelling retained for cold census tooling.
    declared_cost_kind: DeclaredCostKind,
    declared_cost: Option<String>,
    /// Declaration surface; Rustler sets the private marker during lowering.
    authoring_surface: AuthoringSurface,
    /// When `true`, the user function has `caller: &Pid` as its first
    /// parameter and `residents: &mut ResidentOps` as its last parameter,
    /// sandwiching the normal Erlang-arity arguments. The generated process
    /// registry shim passes both through to the inner function.
    wants_process: bool,
    rustler_callback: Option<syn::Path>,
    /// Dirty-scheduler class. `Normal` is the default in-scheduler BIF;
    /// `DirtyCpu` / `DirtyIo` offload the body behind a trap. DREAM-native
    /// bodies retain cooperative cancellation; generated Rustler companions
    /// run to completion after admission, matching ERTS.
    schedule: Schedule,
    /// Which component owns reduction charging beyond ordinary descriptor
    /// dispatch. This is registration metadata only; generated runtime paths
    /// never branch on it.
    charge_owner: ChargeOwner,
    /// Optional capability tag. `Some(tag)` gates this BIF's presence on `tag`
    /// being in the VM's construction-time capability set, so the BIF is absent,
    /// not merely erroring, on a VM without it. `None` (the default) is an
    /// unconditional BIF. Only supported on the plain form (no `wants_process`).
    capability: Option<String>,
    /// Whether BEAM may resolve this registration through ordinary external
    /// MFA lookup or only from the declaring module's local NIF stub.
    visibility: Visibility,
}

/// BEAM-side lookup visibility of a lexical `#[bif]` registration.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Visibility {
    Public,
    PrivateNif,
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
    let mut rustler_callback: Option<syn::Path> = None;
    let mut schedule: Schedule = Schedule::Normal;
    let mut charge_owner: Option<ChargeOwner> = None;
    let mut capability: Option<String> = None;
    let mut visibility = Visibility::Public;

    for meta in &metas {
        match meta {
            Meta::NameValue(MetaNameValue {
                path,
                value: Expr::Path(callback),
                ..
            }) if path.is_ident("__dreamvm_rustler_callback") => {
                rustler_callback = Some(callback.path.clone());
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
                        // Compatibility-only macro handshake. The Rustler shim's
                        // `#[nif]` lowering emits this marker so metadata and
                        // callback classification remain exact. It is
                        // syntactically public only because proc-macro output
                        // crosses crates; handwritten DREAM-native BIFs must
                        // use plain `#[bif]` and must not claim this provenance.
                        // Rust cannot authenticate proc-macro provenance, so
                        // this is an unsupported internal convention rather
                        // than a hostile-native-code security boundary.
                        if let Lit::Str(s) = lit
                            && s.value() == "rustler"
                        {
                            authoring_surface = AuthoringSurface::Rustler;
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "__dreamvm_authoring is generated Rustler compatibility plumbing; \
                                 DREAM-native code must omit it and use plain #[bif]",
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
    // `DeclaredBifCostProvenance`.
    if rustler_callback.is_some()
        && (!wants_process || !matches!(authoring_surface, AuthoringSurface::Rustler))
    {
        return Err(syn::Error::new(
            Span::call_site(),
            "__dreamvm_rustler_callback requires generated process-aware Rustler authoring",
        ));
    }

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
        rustler_callback,
        schedule,
        charge_owner: charge_owner.unwrap_or(ChargeOwner::Descriptor),
        capability,
        visibility,
    })
}

// ---------------------------------------------------------------------------
// Macro expansion
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum CallbackShape {
    V1Stateless,
    V1Process,
    V2Stateless,
    V2Env,
    CompatV1Stateless,
    CompatV1Process,
}

impl CallbackShape {
    fn is_core_v2(self) -> bool {
        matches!(
            self,
            Self::V2Stateless | Self::V2Env | Self::CompatV1Stateless | Self::CompatV1Process
        )
    }
}

fn expand_bif(attr: TokenStream2, user_fn: ItemFn) -> syn::Result<TokenStream2> {
    let args = parse_bif_args(attr)?;
    let Some(shape) = classify_callback_shape(&user_fn, args.wants_process) else {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            "#[bif] requires a lexical NativeCall/BifArgs callback returning NativeOutcome",
        ));
    };
    if args.schedule.is_dirty()
        && !(shape == CallbackShape::V1Process
            && args.authoring_surface == AuthoringSurface::Rustler)
    {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            "dirty scheduling requires a generated Rustler process callback",
        ));
    }
    if args.wants_process && args.capability.is_some() {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            "capability tags require a stateless callback",
        ));
    }
    let arity = args.arity.ok_or_else(|| {
        syn::Error::new_spanned(
            &user_fn.sig,
            "a NativeCall/BifArgs BIF signature requires an explicit BEAM `arity = N`",
        )
    })?;
    let resolved_name = args
        .name
        .clone()
        .unwrap_or_else(|| user_fn.sig.ident.to_string());
    let orig_name = &user_fn.sig.ident;
    let inner_name = format_ident!("{}_inner", orig_name);
    let shim_name = format_ident!("{}_shim", orig_name);
    let inner_fn = build_inner_fn(&user_fn, &inner_name);
    let shim_fn = match shape {
        CallbackShape::V1Process => build_selected_process_shim_fn(&shim_name, &inner_name, arity),
        CallbackShape::V1Stateless => build_selected_shim_fn(&shim_name, &inner_name, arity),
        CallbackShape::V2Stateless => build_v2_stateless_shim_fn(&shim_name, &inner_name, arity),
        CallbackShape::V2Env => build_v2_env_shim_fn(&shim_name, &inner_name, arity),
        CallbackShape::CompatV1Stateless => {
            build_compat_v1_stateless_shim_fn(&shim_name, &inner_name, arity)
        }
        CallbackShape::CompatV1Process => {
            build_compat_v1_process_shim_fn(&shim_name, &inner_name, arity)
        }
    };
    let cost_is_dynamic = args.cost.is_dynamic();
    // Metadata names remain stable for wrapper interception.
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
        pub const #bif_const: ::dreamvm_bif_traits::BifDeclaration =
            ::dreamvm_bif_traits::BifDeclaration {
                module: #module_str,
                function: #bif_name_str,
                arity: #arity_val,
                native_impl: env!("CARGO_PKG_NAME"),
            };
    };

    let declaration_submit = quote! {
        ::inventory::submit! {
            ::dreamvm_bif_traits::BifDeclaration {
                module: #module_str,
                function: #bif_name_str,
                arity: #arity_val,
                native_impl: env!("CARGO_PKG_NAME"),
            }
        }
    };

    if shape.is_core_v2() {
        args.cost.validate_arity_bounds(arity as usize)?;
        let base_cost_token = if cost_is_dynamic {
            quote! { 1u32 }
        } else {
            args.cost.to_static_cost_token()
        };
        let capability_token = match &args.capability {
            Some(tag) => quote! { ::core::option::Option::Some(#tag) },
            None => quote! { ::core::option::Option::None },
        };
        let is_public_lit = matches!(args.visibility, Visibility::Public);
        let wants_process_lit = args.wants_process;
        let inventory_submit = quote! {
            ::inventory::submit! {
                ::dreamvm_core_bif::CoreBifRegistration {
                    module: #module_str,
                    function: #bif_name_str,
                    arity: #arity_val,
                    base_cost: #base_cost_token,
                    capability: #capability_token,
                    is_public: #is_public_lit,
                    wants_process: #wants_process_lit,
                    func: #shim_name,
                    native_impl: ::core::env!("CARGO_PKG_NAME"),
                    origin: ::core::module_path!(),
                }
            }
        };
        return Ok(quote! {
            #inner_fn
            #shim_fn
            #metadata
            #declaration_submit
            #inventory_submit
        });
    }

    let selected_cost_fn_name = format_ident!("{}_selected_cost", orig_name);
    let selected_cost_fn = if cost_is_dynamic {
        let body = args.cost.to_selected_token_stream(arity as usize)?;
        quote! {
            /// Lexical dynamic-cost callback generated by `#[bif]`.
            #[doc(hidden)]
            #[inline]
            fn #selected_cost_fn_name(args: ::dreamvm_bif_traits::BifArgs<'_>) -> u32 {
                debug_assert_eq!(args.len(), #arity_val as usize);
                #body
            }
        }
    } else {
        quote! {}
    };
    let static_cost_token = args.cost.to_static_cost_token();
    let selected_cost_model_token = if cost_is_dynamic {
        let expression = args
            .declared_cost
            .as_ref()
            .expect("dynamic costs retain their authored expression");
        quote! {
            ::dreamvm_bif_traits::BifCostModel::NativeCallback {
                callback: #selected_cost_fn_name as ::dreamvm_bif_traits::BifCostFn,
                expression: #expression,
            }
        }
    } else {
        quote! { ::dreamvm_bif_traits::BifCostModel::Constant(#static_cost_token) }
    };

    // Complete cold cost metadata shared by all three registration poles.
    // Runtime dispatch/accounting never reads this record.
    let cost_origin_token = if args.cost_explicit {
        quote! { ::dreamvm_bif_traits::DeclaredBifCostProvenance::Explicit }
    } else {
        quote! { ::dreamvm_bif_traits::DeclaredBifCostProvenance::Default }
    };
    let charge_owner_token = match args.charge_owner {
        ChargeOwner::Descriptor => {
            quote! { ::dreamvm_bif_traits::ReductionChargeOwner::DispatchDescriptor }
        }
        ChargeOwner::Body => {
            quote! { ::dreamvm_bif_traits::ReductionChargeOwner::DispatchDescriptorAndBody }
        }
        ChargeOwner::Continuation => {
            quote! { ::dreamvm_bif_traits::ReductionChargeOwner::DispatchDescriptorAndContinuation }
        }
        ChargeOwner::Intercept => {
            quote! { ::dreamvm_bif_traits::ReductionChargeOwner::RuntimeIntercept }
        }
    };
    let schedule_token = match args.schedule {
        Schedule::Normal => quote! { ::dreamvm_bif_traits::BifSchedule::Normal },
        Schedule::DirtyCpu => quote! { ::dreamvm_bif_traits::BifSchedule::DirtyCpu },
        Schedule::DirtyIo => quote! { ::dreamvm_bif_traits::BifSchedule::DirtyIo },
    };
    let rustler_call_token = match &args.rustler_callback {
        Some(callback) => quote! {
            Some(::dreamvm_process::process_bif::SelectedRustlerCall {
                callback: #callback,
                schedule: #schedule_token,
                arity: #arity_val,
            })
        },
        None => quote! { None },
    };
    let authoring_surface_token = match args.authoring_surface {
        AuthoringSurface::DreamBif => {
            quote! { ::dreamvm_bif_traits::NativeAuthoringSurface::DreamBif }
        }
        AuthoringSurface::Rustler => {
            quote! { ::dreamvm_bif_traits::NativeAuthoringSurface::Rustler }
        }
    };
    let declared_cost_kind_token = match args.declared_cost_kind {
        DeclaredCostKind::Default => quote! { ::dreamvm_bif_traits::DeclaredBifCostKind::Default },
        DeclaredCostKind::Literal => quote! { ::dreamvm_bif_traits::DeclaredBifCostKind::Literal },
        DeclaredCostKind::ConstPath => {
            quote! { ::dreamvm_bif_traits::DeclaredBifCostKind::ConstPath }
        }
        DeclaredCostKind::DynamicDsl => {
            quote! { ::dreamvm_bif_traits::DeclaredBifCostKind::DynamicDsl }
        }
    };
    let declared_cost = if cost_is_dynamic {
        None
    } else {
        args.declared_cost.as_ref()
    };
    let declared_cost_token = match declared_cost {
        Some(spelling) => quote! { ::core::option::Option::Some(#spelling) },
        None => quote! { ::core::option::Option::None },
    };
    let cost_metadata_token = quote! {
        ::dreamvm_bif_traits::BifCostMetadata::declared(
            #cost_origin_token,
            #charge_owner_token,
            #schedule_token,
            #authoring_surface_token,
            #declared_cost_kind_token,
            #declared_cost_token,
        )
    };

    let visibility_token = match args.visibility {
        Visibility::Public => quote! { ::dreamvm_bif_traits::BifVisibility::Public },
        Visibility::PrivateNif => quote! { ::dreamvm_bif_traits::BifVisibility::PrivateNif },
    };
    let inventory_submit = if shape == CallbackShape::V1Process {
        quote! {
            ::dreamvm_process::__dreamvm_selected_process_bif! {
                ::inventory::submit! {
                    ::dreamvm_process::ProcessBifRegistration {
                        module: #module_str,
                        function: #bif_name_str,
                        arity: #arity_val,
                        visibility: #visibility_token,
                        cost_model: #selected_cost_model_token,
                        cost_metadata: #cost_metadata_token,
                        func: #shim_name,
                        rustler_call: #rustler_call_token,
                        origin: ::core::module_path!(),
                        native_impl: ::core::env!("CARGO_PKG_NAME"),
                    }
                }
            }
        }
    } else {
        let capability_token = match &args.capability {
            Some(tag) => quote! { ::core::option::Option::Some(#tag) },
            None => quote! { ::core::option::Option::None },
        };
        quote! {
            ::inventory::submit! {
                ::dreamvm_bif_traits::BifRegistration {
                    module: #module_str,
                    function: #bif_name_str,
                    arity: #arity_val,
                    cost_model: #selected_cost_model_token,
                    func: #shim_name,
                    cost_metadata: #cost_metadata_token,
                    capability: #capability_token,
                    visibility: #visibility_token,
                    native_impl: ::core::env!("CARGO_PKG_NAME"),
                    origin: ::core::module_path!(),
                }
            }
        }
    };
    Ok(quote! {
        #inner_fn
        #selected_cost_fn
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
    // even when the user wrote `pub fn`. Runtime entry is through the generated
    // inventory shim and its complete descriptor.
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
// A lexical NativeCall/BifArgs adapter used by the canonical BIF registry.
// The shim asserts arity and calls the declared lexical callback. It does
// not charge reductions or catch panics; the canonical dispatch table owns
// accounting and panic isolation around the callback.
// ---------------------------------------------------------------------------

fn build_selected_shim_fn(shim_name: &Ident, inner_name: &Ident, arity: u32) -> TokenStream2 {
    quote! {
        /// Selected lexical stateless-BIF shim generated by `#[bif]`.
        #[doc(hidden)]
        pub fn #shim_name<'call>(
            call: &mut ::dreamvm_bif_traits::NativeCall<'call>,
            args: ::dreamvm_bif_traits::BifArgs<'call>,
        ) -> ::dreamvm_bif_traits::NativeOutcome<'call> {
            debug_assert_eq!(
                args.len(),
                #arity as usize,
                "selected BIF {} called with wrong argument count",
                stringify!(#shim_name),
            );
            #inner_name(call, args)
        }
    }
}

fn build_selected_process_shim_fn(
    shim_name: &Ident,
    inner_name: &Ident,
    arity: u32,
) -> TokenStream2 {
    quote! {
        /// Selected lexical process-BIF shim generated by `#[bif]`.
        #[doc(hidden)]
        pub fn #shim_name<'call, 'resident>(
            caller: &::dreamvm_term::Pid,
            call: &mut ::dreamvm_bif_traits::NativeCall<'call>,
            args: ::dreamvm_bif_traits::BifArgs<'call>,
            process: &mut ::dreamvm_process::ProcessBifContext<'resident>,
        ) -> ::dreamvm_bif_traits::NativeOutcome<'call> {
            debug_assert_eq!(
                args.len(),
                #arity as usize,
                "selected process BIF {} called with wrong argument count",
                stringify!(#shim_name),
            );
            #inner_name(caller, call, args, process)
        }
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

fn classify_callback_shape(user_fn: &ItemFn, wants_process: bool) -> Option<CallbackShape> {
    if has_v2_env_signature(user_fn) {
        return Some(CallbackShape::V2Env);
    }
    if wants_process {
        if has_selected_process_signature(user_fn) {
            return Some(CallbackShape::V1Process);
        }
        if has_compat_v1_process_signature(user_fn) {
            return Some(CallbackShape::CompatV1Process);
        }
        None
    } else {
        if has_selected_native_signature(user_fn) {
            return Some(CallbackShape::V1Stateless);
        }
        if has_v2_stateless_signature(user_fn) {
            return Some(CallbackShape::V2Stateless);
        }
        if has_compat_v1_stateless_signature(user_fn) {
            return Some(CallbackShape::CompatV1Stateless);
        }
        None
    }
}

/// Whether a body already uses the selected stateless native callback shape.
///
/// Proc macros see syntax rather than resolved types, so the final path
/// segments are the exact available evidence. A selected body has one mutable
/// `NativeCall` reference, one `BifArgs` value, and returns `NativeOutcome`
/// directly. Its BEAM arity must be declared because the Rust signature no
/// longer repeats one parameter per BEAM argument.
fn has_selected_native_signature(user_fn: &ItemFn) -> bool {
    let mut inputs = user_fn.sig.inputs.iter();
    let Some(FnArg::Typed(call)) = inputs.next() else {
        return false;
    };
    let Type::Reference(call_ref) = call.ty.as_ref() else {
        return false;
    };
    if call_ref.mutability.is_none() || !type_path_ends_with(&call_ref.elem, "NativeCall") {
        return false;
    }

    let Some(FnArg::Typed(args)) = inputs.next() else {
        return false;
    };
    if !type_path_ends_with(&args.ty, "BifArgs") || inputs.next().is_some() {
        return false;
    }

    let ReturnType::Type(_, output) = &user_fn.sig.output else {
        return false;
    };
    type_path_ends_with(output, "NativeOutcome")
}

/// Whether a process-aware body uses the lexical resident callback shape.
fn has_selected_process_signature(user_fn: &ItemFn) -> bool {
    let mut inputs = user_fn.sig.inputs.iter();
    let Some(FnArg::Typed(caller)) = inputs.next() else {
        return false;
    };
    let Type::Reference(caller_ref) = caller.ty.as_ref() else {
        return false;
    };
    if caller_ref.mutability.is_some() || !type_path_ends_with(&caller_ref.elem, "Pid") {
        return false;
    }

    let Some(FnArg::Typed(call)) = inputs.next() else {
        return false;
    };
    let Type::Reference(call_ref) = call.ty.as_ref() else {
        return false;
    };
    if call_ref.mutability.is_none() || !type_path_ends_with(&call_ref.elem, "NativeCall") {
        return false;
    }

    let Some(FnArg::Typed(args)) = inputs.next() else {
        return false;
    };
    if !type_path_ends_with(&args.ty, "BifArgs") {
        return false;
    }

    let Some(FnArg::Typed(process)) = inputs.next() else {
        return false;
    };
    let Type::Reference(process_ref) = process.ty.as_ref() else {
        return false;
    };
    if process_ref.mutability.is_none()
        || !type_path_ends_with(&process_ref.elem, "ProcessBifContext")
        || inputs.next().is_some()
    {
        return false;
    }

    let ReturnType::Type(_, output) = &user_fn.sig.output else {
        return false;
    };
    type_path_ends_with(output, "NativeOutcome")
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
    if env_ref.mutability.is_none() || !type_path_ends_with(&env_ref.elem, "CoreBifEnv") {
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
