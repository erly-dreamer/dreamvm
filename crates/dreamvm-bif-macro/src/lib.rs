//! `dreamvm-bif-macro`: the `#[bif]` attribute macro for DREAM.
//!
//! Provides the canonical BIF authoring surface from v0.2 onward (ADR 0003).
//! Annotate a Rust function with `#[bif(...)]` to generate the BIF
//! dispatch wiring, reduction accounting, and panic isolation automatically.
//!
//! ## Usage
//!
//! ```text
//! #[dreamvm_bif_macro::bif(module = "math", name = "add", arity = 2, cost = 1)]
//! fn add(a: i64, b: i64) -> i64 {
//!     a + b
//! }
//! ```
//!
//! Synchronous functions may accept owned `Decode` values or immutable
//! `DecodeRef` borrows such as `&str` and `&[u8]`. Their owned return value is
//! encoded automatically. A conversion failure becomes `error:badarg` before
//! the body runs. Spell an argument as `Term` or `&Term`, or a return as
//! `Term`, to use the raw representation deliberately.
//!
//! ## `_inner` / `_shim` suffix convention
//!
//! Every `#[bif(...)]` invocation generates two callables beyond the per-pool
//! monomorphized wrapper (`bif_X_bif`):
//!
//! ### `bif_X_inner`
//!
//! The user's original function body, renamed. Carries the user's exact
//! parameter list and return type (`Result<Term, Exception>` for normal BIFs,
//! `Result<NativeOutcome, Exception>` for trapping BIFs, etc.).
//!
//! **Intended callers**: unit tests and cross-BIF chaining (one BIF
//! delegating to another's logic directly, without going through the
//! registry). Using `_inner` from another BIF is the correct pattern for
//! intra-crate delegation -- it calls the raw function without arity
//! assertion overhead and gives back the original return type.
//!
//! **Not intended for**: interp dispatch code. The interpreter must go
//! through `BifTable::dispatch` so reduction accounting and `NativeOutcome`
//! wrapping are applied uniformly.
//!
//! ### `bif_X_shim`
//!
//! A thin registry-adapter wrapper. Its signature depends on the BIF kind:
//!
//! Normal BIF (`wants_process = false`):
//! ```text
//! pub fn bif_X_shim(args: &[Term]) -> NativeOutcome
//! ```
//!
//! Process-aware BIF (`wants_process = true`):
//! ```text
//! pub fn bif_X_shim(
//!     caller: <caller_type>,
//!     args: &[Term],
//!     table: <table_type>,
//! ) -> NativeOutcome
//! ```
//!
//! The shim asserts arity (`debug_assert_eq!`), decodes typed arguments, calls
//! `_inner`, and encodes typed returns. It does NOT charge reductions or catch
//! panics; those live on the `_bif` wrapper used by the pool/JIT dispatch path.
//!
//! **Intended callers**: `BIF_REGISTRY` and `PROCESS_BIF_REGISTRY` field
//! initialisers (`func: bif_X_shim`). That is the only sanctioned call site.
//! The BIF table resolves a shim at dispatch time; the interp never calls a
//! shim directly by name.
//!
//! **PITFALL -- do not call `_shim` from interp dispatch code or from another
//! BIF body.** Doing so couples two BIFs through the registry adapter layer,
//! bypasses the intended call path, and silently skips reduction accounting.
//! If one BIF needs to invoke another's logic:
//! - Use `bif_X_inner(...)` directly (correct for intra-crate chaining).
//! - Or restructure the shared logic into a plain helper function that both
//!   BIFs call (preferred when the shared path is non-trivial).
//!
//! `cargo xtask check-shim-callers` enforces this rule: it reports every
//! source file outside `BIF_REGISTRY`/`PROCESS_BIF_REGISTRY` declarations,
//! the macro crate itself, and test files that contains a direct `_shim(`
//! call expression.
//!
//! ### Neither suffix -- `bif_X_bif`
//!
//! The per-pool monomorphized wrapper (generic over `P: SchedulingPolicy`)
//! is the dispatch-loop entry point. The pool calls `bif_X_bif` directly;
//! it charges reductions and catches panics. Do not call this from BIF body
//! code; it is generated for the pool/JIT path only.
//!
//! ### Summary table
//!
//! | Callable      | Signature shape            | Intended caller             |
//! |---------------|----------------------------|-----------------------------|
//! | `bif_X_inner` | user's original signature  | unit tests, cross-BIF chain |
//! | `bif_X_shim`  | `&[Term] -> NativeOutcome`     | BIF_REGISTRY field only     |
//! | `bif_X_bif`   | `<P, Proc>(...) -> Term`   | pool / JIT dispatch path    |
//!
//! ## Generated code shape (normal BIF)
//!
//! For a raw `fn bif_add(a: Term, b: Term) -> Result<Term, Exception>` body,
//! the macro emits approximately:
//!
//! ```text
//! // 1. Inner function -- user body unchanged, renamed.
//! fn bif_add_inner(a: Term, b: Term) -> Result<Term, Exception> { ... }
//!
//! // 2. Cost function -- evaluated per call.
//! fn bif_add_cost(_a: &Term, _b: &Term) -> u32 { 1u32 }
//!
//! // 3. Per-pool monomorphized wrapper.
//! pub fn bif_add_bif<P, Proc>(
//!     process: &mut Proc,
//!     args: &[::dreamvm_term::Term],
//! ) -> ::dreamvm_term::Term
//! where
//!     P: ::dreamvm_bif_traits::SchedulingPolicy,
//!     Proc: ::dreamvm_bif_traits::BifProcess,
//! {
//!     let a = args[0].clone();
//!     let b = args[1].clone();
//!     let __raw_cost: u32 = bif_add_cost(&a, &b);
//!     let __cost = __raw_cost
//!         .saturating_mul(P::COST_MULTIPLIER_NUMERATOR)
//!         .checked_div(P::COST_MULTIPLIER_DENOMINATOR)
//!         .unwrap_or(0);
//!     process.charge_reductions(__cost);
//!     match ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(|| bif_add_inner(a, b))) {
//!         Ok(Ok(t)) => t,
//!         Ok(Err(exc)) => {
//!             process.set_exception(exc);
//!             ::dreamvm_term::Term::NON_VALUE
//!         }
//!         Err(_payload) => {
//!             // OnceLock-cached atom; Term::atom wraps it at index=0.
//!             process.set_exception(::dreamvm_error::Exception::error(
//!                 ::dreamvm_term::Term::atom(/* "rust_panic" atom */),
//!             ));
//!             ::dreamvm_term::Term::NON_VALUE
//!         }
//!     }
//! }
//! ```
//!
//! ## Generated code shape (`wants_process = true`)
//!
//! When `wants_process = true` is set, the user writes an inner function with
//! `caller: &Pid` as the first parameter and `table: &mut ConcreteType` as the
//! last, sandwiching the normal Erlang-arity arguments:
//!
//! ```text
//! #[bif(module = "erlang", name = "self", arity = 0, cost = 1, wants_process = true)]
//! fn bif_self(caller: &Pid, table: &mut ProcessTable) -> Result<Term, Exception> {
//!     Ok(Term(Repr::Pid(caller.clone())))
//! }
//! ```
//!
//! The generated wrapper adds `caller` and `table` as extra parameters. The
//! table type is taken directly from the user's last parameter type (concrete,
//! not generic), so the inner call type-checks without a generic bound:
//!
//! ```text
//! pub fn bif_self_bif<P, Proc>(
//!     process: &mut Proc,
//!     caller: &::dreamvm_term::Pid,
//!     table: &mut ProcessTable,   // concrete -- from user's fn signature
//!     args: &[::dreamvm_term::Term],
//! ) -> ::dreamvm_term::Term
//! where
//!     P: ::dreamvm_bif_traits::SchedulingPolicy,
//!     Proc: ::dreamvm_bif_traits::BifProcess,
//! { ... }
//! ```
//!
//! The inner fn is renamed to `bif_self_inner`; the cost fn sees only the
//! middle `arity` params (empty for arity=0). This matches the v0.2
//! hand-written `ProcessBifFn` signature shape exactly.
//!
//! ## Arity validation (`wants_process = true`)
//!
//! When `wants_process = true`, the Rust function must have exactly
//! `arity + 2` parameters: the first is `caller` and the last is `table`.
//! The middle `arity` parameters are the Erlang arguments extracted from
//! `args`. For example, `erlang:spawn/3` with `wants_process = true` expects
//! a Rust function with 5 parameters: `caller`, 3 Erlang args, `table`.
//!
//! ## Inventory registration
//!
//! For a normal (`wants_process = false`) BIF the macro emits an
//! `inventory::submit!` registration so the runtime can collect every BIF
//! into its dispatch table at startup:
//!
//! ```text
//! ::inventory::submit! {
//!     ::dreamvm_error::BifRegistration {
//!         module: "erlang", function: "+", arity: 2, cost: ..., func: bif_X_shim,
//!     }
//! }
//! ```
//!
//! The `BifRegistration` type lives in `dreamvm-error` (a non-proc-macro
//! crate -- a proc-macro crate cannot export runtime types). For
//! `wants_process = true` BIFs, whose shim has a different signature
//! (`caller` + `table`), the generated `inventory::submit!` targets
//! `dreamvm_process::ProcessBifRegistration` instead -- the shared
//! process-aware type `ProcessBifTable::new` collects.
//!
//! Because the expansion emits `::inventory::submit!`, **a consumer crate
//! defining normal `#[bif]`s must depend directly on `inventory`** (in
//! addition to `dreamvm-bif-traits`, `dreamvm-term`, `dreamvm-error`, and
//! `erly-symbols`). The reference is purely macro-generated, so a plain
//! source grep will not surface it; omitting the dependency fails to compile.
//!
//! ## Cost DSL
//!
//! `cost` accepts a literal integer or a quoted DSL string:
//! - `cost = 1` -- constant cost.
//! - `cost = "len(arg1) / 16"` -- proportional to list length.
//! - `cost = "len(arg1) * len(arg2)"` -- cross-product cost.
//!
//! Phase 1 (v0.2) scope: literal integers and `len(argN)` calls combined
//! with `+`, `-`, `*`, `/`. See `cost` module for the grammar.
//!
//! ## SchedulingPolicy path
//!
//! The generated wrapper references `::dreamvm_bif_traits::SchedulingPolicy`
//! and `::dreamvm_bif_traits::BifProcess` as trait bounds. These are resolved
//! in the **consumer crate's** compile context; the macro crate itself does NOT
//! depend on `dreamvm-bif-traits` at compile time. B3 (the `dreamvm-bif-erlang`
//! rewrite) is the first real consumer; `dreamvm-interp::ProcessImpl<P>`
//! implements both traits via blanket impl.
//!
//! ## Layer
//!
//! Proc-macro crates sit outside the runtime layer graph (ADR 0001).
//! `dreamvm-bif-macro` appears in the `excluded` set in
//! `crates/xtask/src/main.rs`. Runtime types (`dreamvm-term`,
//! `dreamvm-error`, `dreamvm-bif-traits`, `erly-symbols`, `inventory`) are
//! referenced only in generated token streams, not as Cargo dependencies of
//! this crate.

extern crate proc_macro;

use proc_macro::TokenStream;
use proc_macro_crate::{FoundCrate, crate_name};
use proc_macro2::{Group, Span, TokenStream as TokenStream2, TokenTree};
use quote::{format_ident, quote};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::{
    Expr, ExprLit, FnArg, Ident, ItemFn, Lit, Meta, MetaNameValue, Pat, PatIdent, ReturnType,
    Token, Type, parse_macro_input,
};

mod cost;

use cost::CostExpr;

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

/// The `#[bif]` attribute macro.
///
/// Annotates a Rust function to declare it as a BEAM BIF. Generates:
/// - A renamed inner function carrying the user's body.
/// - A cost-compute function from the `cost` DSL expression.
/// - A per-pool monomorphized wrapper `fn <name>_bif<P: SchedulingPolicy>`.
///
/// ## Required attributes
///
/// - `module = "<erlang-module>"` -- the BEAM module name (e.g. `"erlang"`).
/// - `name = "<function-name>"` -- the BEAM function name (e.g. `"+"`).
/// - `arity = <N>` -- the BEAM arity; must match the Rust parameter count after
///   excluding an environment, process context, or dirty cancel token.
/// - `cost = <expr>` -- reduction cost; literal integer or DSL string.
///
/// ## Optional attributes
///
/// - `wants_env = true` -- prepend `&mut dyn EnvOps` for non-suspending VM
///   effects.
/// - `wants_process = true` -- use the lower component process/table form.
/// - `schedule = "dirty_cpu" | "dirty_io"` -- decode owned arguments and run
///   blocking work through the dirty scheduler contract.
///
/// ## Consumer requirements
///
/// Application crates should depend on `dreamvm-native`; generated paths then
/// route through its hidden implementation facade, including the typed codec.
/// Lower component crates instead provide the component dependencies named by
/// the expansion (`dreamvm-bif-traits`, `dreamvm-term`, `dreamvm-error`,
/// `erly-symbols`, `dreamvm-nif` when typed signatures are used, and
/// `inventory` for registration).
#[proc_macro_attribute]
pub fn bif(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr2 = TokenStream2::from(attr);
    let user_fn = parse_macro_input!(item as ItemFn);

    match expand_bif(attr2, user_fn) {
        Ok(ts) => rewrite_for_sdk_facade(ts).into(),
        Err(e) => e.to_compile_error().into(),
    }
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

    let facade = match crate_name("dreamvm-native") {
        Ok(FoundCrate::Name(name)) => Ident::new(&name, Span::call_site()),
        Ok(FoundCrate::Itself) | Err(_) => return stream,
    };

    rewrite_runtime_paths(stream, &facade)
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
    module: String,
    name: String,
    arity: u32,
    cost: CostExpr,
    /// When `true`, the user function has `caller: &Pid` as its first
    /// parameter and `table: &mut ProcTable` as its last parameter,
    /// sandwiching the normal Erlang-arity arguments. The generated wrapper
    /// gains two extra parameters (`caller` and `table`) and passes them
    /// through to the inner function. See the crate-level doc for the full
    /// generated shape.
    wants_process: bool,
    /// When `true`, the user function's first parameter is
    /// `env: &mut dyn dreamvm_bif_traits::EnvOps` -- the erased `Env` facade
    /// (v0.8 B3 / the reachability unblock). The remaining `arity` parameters
    /// are the Erlang-level arguments. This is the Env-holding BIF form: the
    /// body reaches send / monitor / timers / registry / the messaging
    /// vocabulary through one handle instead of driving `ProcessTable` by hand.
    ///
    /// The pole is `NoSuspend` by construction: `EnvOps` carries no suspend
    /// verb, so a `#[bif]` body cannot park (`03-env-and-suspend.md`).
    /// Mutually exclusive with `wants_process` (that form's `&mut ProcessTable`
    /// is the same borrow the `Env` already holds) and with `dirty` (a dirty
    /// body crosses a thread boundary and can borrow neither).
    wants_env: bool,
    /// Dirty-scheduler class (NIF-4). `Normal` is the default in-scheduler BIF;
    /// `DirtyCpu` / `DirtyIo` offload the body to the tokio blocking pool behind
    /// a cancellable trap (see the crate-level "dirty BIF" doc). Currently the
    /// codegen is identical for cpu vs io -- both `spawn_blocking` -- but the
    /// class is carried so a future split (dedicated CPU vs IO pools) needs no
    /// authoring change.
    schedule: Schedule,
}

/// The scheduling class of a `#[bif]`, selected by the optional
/// `schedule = "dirty_cpu" | "dirty_io"` attribute (NIF-4).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Schedule {
    /// Default: runs on the scheduler thread in the dispatch loop.
    Normal,
    /// Dirty-CPU: a long compute body offloaded to the blocking pool.
    DirtyCpu,
    /// Dirty-IO: a blocking-IO body offloaded to the blocking pool.
    DirtyIo,
}

impl Schedule {
    fn is_dirty(self) -> bool {
        matches!(self, Schedule::DirtyCpu | Schedule::DirtyIo)
    }
}

fn parse_bif_args(attr: TokenStream2) -> syn::Result<BifArgs> {
    let parser = Punctuated::<Meta, Token![,]>::parse_terminated;
    let metas = parser.parse2(attr)?;

    let mut module: Option<String> = None;
    let mut name: Option<String> = None;
    let mut arity: Option<u32> = None;
    let mut cost: Option<CostExpr> = None;
    let mut wants_process: bool = false;
    let mut wants_env: bool = false;
    let mut schedule: Schedule = Schedule::Normal;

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
                            module = Some(s.value());
                        } else {
                            return Err(syn::Error::new_spanned(
                                lit,
                                "module must be a string literal",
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
                            Lit::Int(n) => CostExpr::Literal(n.base10_parse::<u32>()?),
                            Lit::Str(s) => CostExpr::parse_dsl(&s.value())
                                .map_err(|e| syn::Error::new_spanned(lit, e))?,
                            _ => {
                                return Err(syn::Error::new_spanned(
                                    lit,
                                    "cost must be an integer literal or a DSL string",
                                ));
                            }
                        });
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
                    other => {
                        return Err(syn::Error::new_spanned(
                            path,
                            format!("unknown #[bif] key `{other}`"),
                        ));
                    }
                }
            }
            // Special path-valued case: `cost = SOME_CONST` (a const ident
            // rather than a literal). Let authors share a `const X: u32 = N`
            // across BIFs of the same family rather than copy the literal.
            // Only `cost` accepts a path; the other keys are fixed-shape
            // (string / int / bool literals) and stay strict.
            Meta::NameValue(MetaNameValue {
                path,
                value: Expr::Path(expr_path),
                ..
            }) if path.get_ident().map(|i| i == "cost").unwrap_or(false) => {
                cost = Some(CostExpr::Path(expr_path.path.clone()));
            }
            other => {
                return Err(syn::Error::new_spanned(
                    other,
                    "expected key = value pair in #[bif(...)]",
                ));
            }
        }
    }

    let module = module
        .ok_or_else(|| syn::Error::new(Span::call_site(), "#[bif] requires `module = \"...\"`"))?;
    let name =
        name.ok_or_else(|| syn::Error::new(Span::call_site(), "#[bif] requires `name = \"...\"`"))?;
    let arity =
        arity.ok_or_else(|| syn::Error::new(Span::call_site(), "#[bif] requires `arity = N`"))?;
    let cost = cost.ok_or_else(|| {
        syn::Error::new(
            Span::call_site(),
            "#[bif] requires `cost = N` or `cost = \"expr\"`",
        )
    })?;

    Ok(BifArgs {
        module,
        name,
        arity,
        cost,
        wants_process,
        wants_env,
        schedule,
    })
}

// ---------------------------------------------------------------------------
// Macro expansion
// ---------------------------------------------------------------------------

fn expand_bif(attr: TokenStream2, user_fn: ItemFn) -> syn::Result<TokenStream2> {
    let args = parse_bif_args(attr)?;

    // A dirty BIF's body crosses a thread boundary (it runs on the tokio
    // blocking pool). It cannot also be `wants_process`: the calling process and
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

    // Validate arity against the Rust function's parameter count.
    //
    // `wants_process = true`: the Rust function has `arity + 2` parameters --
    // `caller: &Pid` prepended and `table: &mut ProcTable` appended. The
    // middle `arity` parameters are the Erlang-level arguments.
    //
    // dirty (`schedule = "dirty_*"`): the Rust function has `arity + 1`
    // parameters -- the `arity` Erlang arguments followed by a trailing
    // `token: CancelToken` the body polls at checkpoints to bail on cancel.
    //
    // Normal BIF: `arity` parameters exactly (the Erlang arguments).
    let param_count = user_fn.sig.inputs.len() as u32;
    let expected_param_count = if args.wants_process {
        args.arity + 2
    } else if args.wants_env || args.schedule.is_dirty() {
        args.arity + 1
    } else {
        args.arity
    };
    if param_count != expected_param_count {
        let msg = if args.wants_process {
            format!(
                "#[bif(arity = {}, wants_process = true)] but function has {} parameter(s) \
                 (expected {} = arity + 2: caller + {} Erlang arg(s) + table)",
                args.arity, param_count, expected_param_count, args.arity
            )
        } else if args.wants_env {
            format!(
                "#[bif(arity = {}, wants_env = true)] but function has {} parameter(s) \
                 (expected {} = arity + 1: env: &mut dyn EnvOps + {} Erlang arg(s))",
                args.arity, param_count, expected_param_count, args.arity
            )
        } else if args.schedule.is_dirty() {
            format!(
                "#[bif(arity = {}, schedule = \"dirty_*\")] but function has {} parameter(s) \
                 (expected {} = arity + 1: {} Erlang arg(s) + a trailing token: CancelToken)",
                args.arity, param_count, expected_param_count, args.arity
            )
        } else {
            format!(
                "#[bif(arity = {})] but function has {} parameter(s)",
                args.arity, param_count
            )
        };
        return Err(syn::Error::new_spanned(&user_fn.sig, msg));
    }

    // Dirty type discipline: the Erlang argument parameters must be OWNED. The
    // closure captures them and moves them to the blocking pool, so a borrowed
    // parameter (`&[u8]`, `&str`, `&T`) -- which aliases the input `Term`'s heap
    // backing -- cannot cross the thread boundary (not `Send + 'static`, and a
    // UAF risk once the killed process's heap reclaims). Reject references here
    // with a clear, spanned error rather than let it surface as an opaque
    // "closure is not Send" failure deep in the generated code. The trailing
    // `token: CancelToken` parameter is exempt (it is owned).
    if args.schedule.is_dirty() {
        let erlang_arg_count = args.arity as usize;
        for input in user_fn.sig.inputs.iter().take(erlang_arg_count) {
            if let FnArg::Typed(pat_type) = input
                && matches!(pat_type.ty.as_ref(), Type::Reference(_))
            {
                return Err(syn::Error::new_spanned(
                    &pat_type.ty,
                    "a dirty BIF (schedule = \"dirty_*\") argument must be an OWNED type \
                     (e.g. `Vec<u8>`, `String`, `i64`): the value is decoded via \
                     `dreamvm_nif::Decode` and moved onto the blocking pool, so a borrowed \
                     parameter cannot cross the thread boundary. Take the owned type instead.",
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
    let arity_usize = args.arity as usize;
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
    // Synchronous BIFs may expose codec values directly. Raw `Term` remains
    // the explicit escape hatch. Dirty BIFs keep their separate owned-argument,
    // raw-return contract because their body crosses a thread boundary.
    let typed_sync_return = !args.schedule.is_dirty()
        && !is_native_outcome
        && return_value_type(&user_fn.sig.output).is_some_and(|ty| !is_raw_term_type(ty));
    if typed_sync_return
        && let Some(ty @ Type::Reference(_)) = return_value_type(&user_fn.sig.output)
    {
        return Err(syn::Error::new_spanned(
            ty,
            "a typed BIF return value must be owned and implement `Encode`; return `String` or `Bytes` instead of a borrowed value",
        ));
    }
    // The FAST entry (`bif_X_bif`, the monomorphized pool/JIT wrapper returning
    // a bare `Term`) is emitted ONLY for pure/non-trapping BIFs -- selected
    // statically here at macro-expansion, no runtime branch. A trapping/HO BIF
    // (`is_bif_return`) cannot carry `Trap`/`ApplyFunCall` through a `-> Term`
    // signature, so it gets NO fast entry (it dispatches through the full shim);
    // this is what removes the old pool-wrapper panic-on-Trap/ApplyFunCall arms.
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
            args.arity,
            is_result,
            typed_sync_return,
        )
    } else {
        build_wrapper_fn(
            &wrapper_name,
            &inner_name,
            &cost_fn_name,
            &erlang_param_names,
            &erlang_param_types,
            args.arity,
            is_result,
            typed_sync_return,
        )
    };

    // Metadata constants for the MFA triple. Useful for introspection.
    let module_str = &args.module;
    let bif_name_str = &args.name;
    let arity_val = args.arity;
    let module_const = format_ident!("{}_MODULE", orig_name.to_string().to_uppercase());
    let name_const = format_ident!("{}_NAME", orig_name.to_string().to_uppercase());
    let arity_const = format_ident!("{}_ARITY", orig_name.to_string().to_uppercase());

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
    };

    // Per-registry shim: a thin `&[Term] -> NativeOutcome` (normal / dirty) or
    // `(&Pid, &[Term], &mut TABLE) -> NativeOutcome` (wants_process) wrapper.
    // Used by `BIF_REGISTRY` / `PROCESS_BIF_REGISTRY` so each entry no longer
    // needs a hand-written sibling -- the `#[bif]` macro is the single authoring
    // surface for the whole MFA wiring. A dirty BIF gets a distinct shim that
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
            args.arity,
            is_result,
            is_native_outcome,
            typed_sync_return,
        )
    } else if args.schedule.is_dirty() {
        build_dirty_shim_fn(
            &shim_name,
            &inner_name,
            &erlang_param_names,
            &erlang_param_types,
            token_name.as_ref().expect("dirty guarantees a token param"),
            args.arity,
            is_result,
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
            args.arity,
            is_result,
            is_native_outcome,
            typed_sync_return,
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
    // K3 Gap B: a *dynamic* cost (one referencing `len(argN)`) needs a
    // runtime `BifCostFn` so the production dispatch path can charge
    // proportional to the live input size. A constant cost (`Literal`/`Path`)
    // folds to a `u32` and registers `cost_fn: None`. The slice adapter
    // bridges the per-arg `<name>_cost(&arg1, ...)` signature to the
    // `fn(&[Term]) -> u32` shape the registry stores.
    let cost_is_dynamic = args.cost.is_dynamic();
    let cost_slice_fn_name = format_ident!("{}_cost_slice", orig_name);
    let cost_slice_fn = if cost_is_dynamic && !args.wants_process && !args.wants_env {
        let cost_slice_args: Vec<TokenStream2> = (0..args.arity as usize)
            .map(|i| quote! { &args[#i] })
            .collect();
        quote! {
            /// Size-proportional cost adapter (generated by `#[bif]` for a
            /// dynamic `len(argN)` cost). Bridges the per-arg `_cost` fn to
            /// the `fn(&[Term]) -> u32` shape stored in `BifRegistration`.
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

    let inventory_submit = if args.wants_env {
        // Env-holding BIFs register against `dreamvm_bif_traits::
        // EnvBifRegistration` -- a distinct inventory from the `wants_process`
        // one because the body signature differs (`&mut dyn EnvOps` in place of
        // the `(&Pid, &mut ProcessTable)` pair). `ProcessBifTable::new` folds
        // both inventories into ONE index space, so lookup / cost / IR hinting
        // do not care which pole a process-context BIF came from.
        //
        // Like `ProcessBifRegistration`, the entry carries a flat static cost:
        // the table slot has no size-proportional fast path, so a dynamic
        // `len(argN)` cost folds to the `0u32` fallback.
        let static_cost_token = args.cost.to_static_cost_token();
        quote! {
            ::inventory::submit! {
                ::dreamvm_bif_traits::EnvBifRegistration {
                    module: #module_str,
                    function: #bif_name_str,
                    arity: #arity_val,
                    cost: #static_cost_token,
                    func: #shim_name,
                    origin: ::core::module_path!(),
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
        // `ProcessBifRegistration` carries no `cost_fn`: process BIFs charge a
        // flat static cost (the `ProcessBifTable` slot has no size-proportional
        // fast path), so a dynamic `len(argN)` cost has nowhere to go. It folds
        // to `to_static_cost_token()`'s `0u32` fallback -- the same value the
        // hand-wired array carried. `origin` is `module_path!()` at the
        // submission site so a duplicate-MFA collision across crates names both
        // sides.
        let static_cost_token = args.cost.to_static_cost_token();
        quote! {
            ::inventory::submit! {
                ::dreamvm_process::ProcessBifRegistration {
                    module: #module_str,
                    function: #bif_name_str,
                    arity: #arity_val,
                    cost: #static_cost_token,
                    func: #shim_name,
                    origin: ::core::module_path!(),
                }
            }
        }
    } else {
        let static_cost_token = args.cost.to_static_cost_token();
        let cost_fn_token = if cost_is_dynamic {
            quote! { ::core::option::Option::Some(#cost_slice_fn_name as ::dreamvm_error::BifCostFn) }
        } else {
            quote! { ::core::option::Option::None }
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
            let decode = if matches!(ty, Type::Reference(_)) {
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
    // The shim (FULL entry) returns `NativeOutcome` directly -- the outcome
    // protocol folds the synchronous-raise path into `NativeOutcome::Except`
    // (NIF-1), so there is no outer `Result`. Fold the inner body here:
    //   - `Result<NativeOutcome, Exception>` (is_bif_return = true, trapping/HO
    //     BIFs): the Ok payload is already a `NativeOutcome`; map `Err` to
    //     `Except`.
    //   - `Result<Term, Exception>` (is_result = true, normal): `Ok(t)` ->
    //     `Return(t)`, `Err(e)` -> `Except(e)`.
    //   - bare `Term` (is_result = false): `Return(t)`.
    let inner_call = if is_native_outcome {
        quote! {
            match #raw_call {
                ::std::result::Result::Ok(__outcome) => __outcome,
                ::std::result::Result::Err(__exc) => ::dreamvm_error::NativeOutcome::Except(__exc),
            }
        }
    } else if is_result {
        if typed_return {
            quote! {
                match #raw_call {
                    ::std::result::Result::Ok(__value) => ::dreamvm_error::NativeOutcome::Return(
                        ::dreamvm_nif::encode_owned_to_term(__value),
                    ),
                    ::std::result::Result::Err(__exc) => ::dreamvm_error::NativeOutcome::Except(__exc),
                }
            }
        } else {
            quote! {
                match #raw_call {
                    ::std::result::Result::Ok(__term) => ::dreamvm_error::NativeOutcome::Return(__term),
                    ::std::result::Result::Err(__exc) => ::dreamvm_error::NativeOutcome::Except(__exc),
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
    let inner_call = if is_native_outcome {
        quote! {
            match #raw_call {
                ::std::result::Result::Ok(__outcome) => __outcome,
                ::std::result::Result::Err(__exc) => ::dreamvm_error::NativeOutcome::Except(__exc),
            }
        }
    } else if is_result {
        if typed_return {
            quote! {
                match #raw_call {
                    ::std::result::Result::Ok(__value) => ::dreamvm_error::NativeOutcome::Return(
                        ::dreamvm_nif::encode_owned_to_term(__value),
                    ),
                    ::std::result::Result::Err(__exc) => ::dreamvm_error::NativeOutcome::Except(__exc),
                }
            }
        } else {
            quote! {
                match #raw_call {
                    ::std::result::Result::Ok(__term) => ::dreamvm_error::NativeOutcome::Return(__term),
                    ::std::result::Result::Err(__exc) => ::dreamvm_error::NativeOutcome::Except(__exc),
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
// Dirty-scheduler shim (`schedule = "dirty_cpu" | "dirty_io"`, NIF-4)
// ---------------------------------------------------------------------------

/// Build the registry shim for a dirty BIF.
///
/// A dirty BIF offloads its body to the tokio blocking pool behind a
/// cancellable trap. The generated shim:
///
/// 1. Decodes each Erlang argument to its declared OWNED type via
///    [`dreamvm_nif::Decode`] **on the scheduler thread**, before any thread
///    handoff. A decode failure short-circuits to `error:badarg`. Owned values
///    (`Vec<u8>`, `String`, `i64`, ...) are `Send + 'static`, so they can cross
///    the thread boundary safely; borrowed parameters are rejected at
///    macro-expansion (they alias the input `Term`'s heap backing and cannot
///    cross threads).
/// 2. Under a scheduler slot (`owning_pid_attribution()` is `Some`): runs the
///    inner function on `spawn_blocking`, moving the owned args + a
///    [`CancelToken`] clone into the closure, and returns `NativeOutcome::Trap`.
///    The trap future owns a [`CancelOnDrop`] guard constructed OUTSIDE the
///    async block (captured at creation) so a kill that drops `pending_trap`
///    before the future is ever polled still cancels the token -- the same
///    correctness invariant as `dreamvm-bif-file::trap::trap_io_cancellable`. A
///    `JoinError` (the closure panicked) surfaces as `error:rust_panic`.
/// 3. Off the scheduler (unit tests): runs the inner function synchronously with
///    a never-cancelled token and returns its result directly.
///
/// The inner function is `fn(<owned args...>, token: CancelToken) -> R` where
/// `R` is `Term` or `Result<Term, Exception>`. The consumer crate must depend on
/// `dreamvm-nif`, `dreamvm-resources`, `dreamvm-error`, and `tokio` (the shim
/// references them by absolute path, macro-generated, so a source grep will not
/// surface the need).
fn build_dirty_shim_fn(
    shim_name: &Ident,
    inner_name: &Ident,
    erlang_param_names: &[Ident],
    erlang_param_types: &[&Type],
    token_name: &Ident,
    arity: u32,
    is_result: bool,
) -> TokenStream2 {
    // Typed-arg decode, on the scheduler thread. The `#ty` annotation drives
    // impl selection; `ConvError` folds to `error:badarg` via
    // `From<ConvError> for Exception`. Trait dispatch is SYNTACTIC on the
    // declared type (v0.8 B1's Decode/DecodeRef split): a reference type
    // (`&[u8]`, `&str`) IS the zero-copy borrowed set and decodes via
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
    let spawn_call = if is_result {
        quote! { #inner_name( #( #erlang_param_names, )* __closure_token ) }
    } else {
        quote! {
            ::std::result::Result::<::dreamvm_term::Term, ::dreamvm_error::Exception>::Ok(
                #inner_name( #( #erlang_param_names, )* __closure_token )
            )
        }
    };

    // The synchronous (off-scheduler) inner call, folded to `NativeOutcome`.
    let sync_outcome = if is_result {
        quote! {
            match #inner_name( #( #erlang_param_names, )* #token_name ) {
                ::std::result::Result::Ok(__t) => ::dreamvm_error::NativeOutcome::Return(__t),
                ::std::result::Result::Err(__exc) => ::dreamvm_error::NativeOutcome::Except(__exc),
            }
        }
    } else {
        quote! {
            ::dreamvm_error::NativeOutcome::Return(
                #inner_name( #( #erlang_param_names, )* #token_name )
            )
        }
    };

    // `error:rust_panic` for a panicking dirty closure (surfaced via JoinError),
    // mirroring the pool wrapper's panic isolation. Inline: proc-macro crates
    // cannot export runtime helpers.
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
        /// Decodes owned arguments, then either offloads to the blocking pool
        /// behind a cancellable [`NativeOutcome::Trap`] (under a scheduler slot)
        /// or runs synchronously (off-slot). See `build_dirty_shim_fn`.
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

            // Offload to the blocking pool ONLY under the multi-thread daemon
            // runtime AND a scheduler slot. Three drive modes:
            //   - no runtime (escript / dream_erl / epp): run inline (no reactor;
            //     `Handle::current()` would panic).
            //   - current-thread runtime driven by a manual poll loop (the
            //     `Vm::run_scheduled` embedded facade): run inline -- a
            //     current-thread drive does not pump the blocking pool, so a
            //     `spawn_blocking` trap never resolves there, and with one thread
            //     there is nothing to free.
            //   - multi-thread daemon runtime: offload + trap + cancel.
            // Same `should_offload` rule as `dreamvm-bif-file`'s
            // `trap_io_cancellable`; the attribution check keeps an off-slot
            // caller (no scheduler to resume the trap) synchronous.
            let __offload = ::tokio::runtime::Handle::try_current()
                .map(|__h| {
                    __h.runtime_flavor() == ::tokio::runtime::RuntimeFlavor::MultiThread
                })
                .unwrap_or(false);
            if __offload && ::dreamvm_resources::async_bif::owning_pid_attribution().is_some() {
                let __handle = ::tokio::runtime::Handle::current();
                let __blocking_pool = ::dreamvm_resources::blocking_pool::current();
                let __token = ::dreamvm_resources::cancel::CancelToken::new();
                let __closure_token = __token.clone();
                let __join_handle = __handle.spawn_blocking(move || {
                    ::dreamvm_resources::blocking_pool::run_tracked(
                        __blocking_pool.as_deref(),
                        move || {
                            #spawn_call
                                .map(|__term| ::dreamvm_term::OffHeapTerm::detach(&__term))
                                .map_err(::dreamvm_error::OffHeapException::detach)
                        },
                    )
                });
                // Guard OUTSIDE the async block: captured at future creation,
                // so a kill that drops the trap before it is ever polled
                // still cancels the token.
                let __guard = ::dreamvm_resources::cancel::CancelOnDrop::new(__token);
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
                    match __join_handle.await {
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
    // Reason shape: fixed atom `rust_panic`. A richer `{rust_panic, Msg}`
    // shape lands at v0.3 when the process has an allocator for the message
    // string. Using a OnceLock-cached atom avoids repeated allocation while
    // not relying on a non-existent `Atom::from_static` constructor.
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
/// concrete type is typically `dreamvm_process::ProcessTable` for v0.3 BIFs;
/// any type works at v0.2 (e.g. stub types in compile-pass tests).
///
/// This also avoids introducing a `dreamvm-process` dependency into
/// `dreamvm-bif-traits` (layer 5; `dreamvm-process` is layer 6): the macro
/// emits the type name as a token, not as a trait bound, so no import is
/// needed in the traits crate.
///
/// The inner function is called with `(caller, arg0, ..., argN, table)`,
/// matching the v0.2 hand-written `ProcessBifFn` shape exactly. The Erlang
/// arguments are extracted from `args[0..arity]`; `caller` and `table` are
/// passed through from the wrapper's own parameters.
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
/// omitted return type keeps the legacy compile-time mismatch instead of
/// silently assigning a BEAM representation to Rust's unit value.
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
