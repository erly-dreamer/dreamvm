//! `dreamvm-bif-macro`: the `#[bif]` attribute macro for DREAM.
//!
//! Provides the canonical BIF authoring surface from v0.2 onward (ADR 0003).
//! Annotate a Rust function with `#[bif(...)]` to generate the BIF
//! dispatch wiring, reduction accounting, and panic isolation automatically.
//!
//! ## Usage
//!
//! ```text
//! #[dreamvm_bif_macro::bif(module = "erlang", name = "+", arity = 2, cost = 1)]
//! fn bif_add(a: Term, b: Term) -> Result<Term, Exception> {
//!     // body
//! }
//! ```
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
//! `Result<BifReturn, Exception>` for trapping BIFs, etc.).
//!
//! **Intended callers**: unit tests and cross-BIF chaining (one BIF
//! delegating to another's logic directly, without going through the
//! registry). Using `_inner` from another BIF is the correct pattern for
//! intra-crate delegation -- it calls the raw function without arity
//! assertion overhead and gives back the original return type.
//!
//! **Not intended for**: interp dispatch code. The interpreter must go
//! through `BifTable::dispatch` so reduction accounting and `BifReturn`
//! wrapping are applied uniformly.
//!
//! ### `bif_X_shim`
//!
//! A thin registry-adapter wrapper. Its signature depends on the BIF kind:
//!
//! Normal BIF (`wants_process = false`):
//! ```text
//! pub fn bif_X_shim(args: &[Term]) -> Result<BifReturn, Exception>
//! ```
//!
//! Process-aware BIF (`wants_process = true`):
//! ```text
//! pub fn bif_X_shim(
//!     caller: <caller_type>,
//!     args: &[Term],
//!     table: <table_type>,
//! ) -> Result<BifReturn, Exception>
//! ```
//!
//! The shim asserts arity (`debug_assert_eq!`), clones args out of the slice,
//! and calls `_inner`. It does NOT charge reductions or catch panics; those
//! live on the `_bif` wrapper used by the pool/JIT dispatch path.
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
//! | `bif_X_shim`  | `&[Term] -> BifReturn`     | BIF_REGISTRY field only     |
//! | `bif_X_bif`   | `<P, Proc>(...) -> Term`   | pool / JIT dispatch path    |
//!
//! ## Generated code shape (normal BIF)
//!
//! For the example above the macro emits approximately:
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
//! crate -- a proc-macro crate cannot export runtime types). The generated
//! `inventory::submit!` is suppressed for `wants_process = true` BIFs: those
//! are hand-wired into `PROCESS_BIF_REGISTRY` because their shim has a
//! different signature (`caller` + `table`) that `BifRegistration` does not
//! carry.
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
use proc_macro2::{Span, TokenStream as TokenStream2};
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
/// - `arity = <N>` -- the BEAM arity; must match the Rust parameter count.
/// - `cost = <expr>` -- reduction cost; literal integer or DSL string.
///
/// ## Optional attributes
///
/// None at v0.2. Deferred extensions are documented in the crate scope doc.
///
/// ## Consumer requirements
///
/// The consumer crate must have `dreamvm-bif-traits`, `dreamvm-term`,
/// `dreamvm-error`, `erly-symbols`, and -- for normal (non-process) BIFs that
/// emit an `inventory::submit!` registration -- `inventory` as dependencies.
/// The macro generates code that references types from those crates by
/// absolute path; the `inventory` reference is macro-generated only, so it
/// will not show up in a source grep of the consumer crate.
#[proc_macro_attribute]
pub fn bif(attr: TokenStream, item: TokenStream) -> TokenStream {
    let attr2 = TokenStream2::from(attr);
    let user_fn = parse_macro_input!(item as ItemFn);

    match expand_bif(attr2, user_fn) {
        Ok(ts) => ts.into(),
        Err(e) => e.to_compile_error().into(),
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
}

fn parse_bif_args(attr: TokenStream2) -> syn::Result<BifArgs> {
    let parser = Punctuated::<Meta, Token![,]>::parse_terminated;
    let metas = parser.parse2(attr)?;

    let mut module: Option<String> = None;
    let mut name: Option<String> = None;
    let mut arity: Option<u32> = None;
    let mut cost: Option<CostExpr> = None;
    let mut wants_process: bool = false;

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
    })
}

// ---------------------------------------------------------------------------
// Macro expansion
// ---------------------------------------------------------------------------

fn expand_bif(attr: TokenStream2, user_fn: ItemFn) -> syn::Result<TokenStream2> {
    let args = parse_bif_args(attr)?;

    // Validate arity against the Rust function's parameter count.
    //
    // `wants_process = true`: the Rust function has `arity + 2` parameters --
    // `caller: &Pid` prepended and `table: &mut ProcTable` appended. The
    // middle `arity` parameters are the Erlang-level arguments.
    //
    // Normal BIF: `arity` parameters exactly (the Erlang arguments).
    let param_count = user_fn.sig.inputs.len() as u32;
    let expected_param_count = if args.wants_process {
        args.arity + 2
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
        } else {
            format!(
                "#[bif(arity = {})] but function has {} parameter(s)",
                args.arity, param_count
            )
        };
        return Err(syn::Error::new_spanned(&user_fn.sig, msg));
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

    // For `wants_process = true`, split param lists:
    //   caller_name = all_param_names[0]
    //   erlang_param_names = all_param_names[1..=arity]
    //   table_name = all_param_names[arity + 1]
    // For normal BIFs, all params are the Erlang params.
    let (caller_name, erlang_param_names, table_name): (Option<Ident>, Vec<Ident>, Option<Ident>) =
        if args.wants_process {
            let caller = all_param_names[0].clone();
            // Middle slice: indices 1..1+arity. Safe for arity=0 (empty slice).
            let arity = args.arity as usize;
            let erlang: Vec<Ident> = all_param_names[1..1 + arity].to_vec();
            let table = all_param_names[1 + arity].clone();
            (Some(caller), erlang, Some(table))
        } else {
            (None, all_param_names.clone(), None)
        };

    // Collect parameter types for the cost function signature.
    // For `wants_process`, cost only sees the middle `arity` params.
    let all_param_types: Vec<&Type> = user_fn
        .sig
        .inputs
        .iter()
        .map(|input| match input {
            FnArg::Typed(pt) => &*pt.ty,
            FnArg::Receiver(_) => unreachable!(),
        })
        .collect();

    let erlang_param_types: Vec<&Type> = if args.wants_process {
        let arity = args.arity as usize;
        all_param_types[1..1 + arity].to_vec()
    } else {
        all_param_types.clone()
    };

    let orig_name = &user_fn.sig.ident;
    let inner_name = format_ident!("{}_inner", orig_name);
    let wrapper_name = format_ident!("{}_bif", orig_name);
    let cost_fn_name = format_ident!("{}_cost", orig_name);
    let shim_name = format_ident!("{}_shim", orig_name);

    let inner_fn = build_inner_fn(&user_fn, &inner_name);
    let cost_fn = build_cost_fn(
        &cost_fn_name,
        &erlang_param_names,
        &erlang_param_types,
        &args.cost,
    )?;

    let is_result = is_result_return(&user_fn.sig.output);
    // `is_bif_return` is true when the inner function already returns
    // `Result<BifReturn, Exception>` (chunk 5 of the trap-state-on-process
    // refactor, task #4). In that case the shim must NOT apply
    // `.map(BifReturn::Term)` -- the result is already the correct type.
    let is_bif_return = is_bif_return_result(&user_fn.sig.output);
    let wrapper_fn = if args.wants_process {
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
            &table,
            table_type,
            args.arity,
            is_result,
            is_bif_return,
        )
    } else {
        build_wrapper_fn(
            &wrapper_name,
            &inner_name,
            &cost_fn_name,
            &erlang_param_names,
            args.arity,
            is_result,
            is_bif_return,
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

    // Per-registry shim: a thin `&[Term] -> Result<Term, Exception>` (normal)
    // or `(&Pid, &[Term], &mut TABLE) -> Result<Term, Exception>` (wants_process)
    // wrapper that asserts arity, clones args out of the slice and calls the
    // inner function. Used by `BIF_REGISTRY` / `PROCESS_BIF_REGISTRY` so each
    // entry no longer needs a hand-written sibling -- the `#[bif]` macro is
    // now the single authoring surface for the whole MFA wiring.
    let shim_fn = build_shim_fn(
        &shim_name,
        &inner_name,
        args.wants_process,
        caller_name.as_ref(),
        &erlang_param_names,
        table_name.as_ref(),
        all_param_types.last().map(|v| &**v),
        all_param_types.first().map(|v| &**v),
        args.arity,
        is_result,
        is_bif_return,
    );

    // Inventory registration: non-process-aware BIFs emit an
    // `inventory::submit!` so `BifTable::new` can walk
    // `inventory::iter::<::dreamvm_error::BifRegistration>()` to build the
    // merged dispatch table rather than a hand-curated static array.
    //
    // `wants_process = true` BIFs use `ProcessBifFn` (a different signature)
    // and live in `PROCESS_BIF_REGISTRY`; they are NOT submitted here.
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
    let cost_slice_fn = if cost_is_dynamic && !args.wants_process {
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

    let inventory_submit = if args.wants_process {
        quote! {}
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
// wrapper used by `BIF_REGISTRY` / `PROCESS_BIF_REGISTRY`. The wrapper's role
// is to assert arity, clone arguments out of the args slice and call the
// inner function -- it does NOT charge reductions or catch panics; those live
// on the policy-aware `bif_X_bif` wrapper for the dispatch-loop path.
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn build_shim_fn(
    shim_name: &Ident,
    inner_name: &Ident,
    wants_process: bool,
    caller_name: Option<&Ident>,
    erlang_param_names: &[Ident],
    table_name: Option<&Ident>,
    table_type: Option<&Type>,
    caller_type: Option<&Type>,
    arity: u32,
    is_result: bool,
    is_bif_return: bool,
) -> TokenStream2 {
    let _ = erlang_param_names; // names only matter inside build_inner_fn's body
    let arg_indices: Vec<usize> = (0..arity as usize).collect();
    let raw_call = if wants_process {
        let caller = caller_name.expect("wants_process implies caller_name");
        let table = table_name.expect("wants_process implies table_name");
        quote! {
            #inner_name(
                #caller,
                #( args[#arg_indices].clone(), )*
                #table,
            )
        }
    } else {
        quote! {
            #inner_name(
                #( args[#arg_indices].clone(), )*
            )
        }
    };
    // Inner functions return either:
    //   - `Result<BifReturn, Exception>` (is_bif_return = true, chunk 5+): pass
    //     through directly -- the inner body already carries the trap future.
    //   - `Result<Term, Exception>` (is_result = true, normal): wrap with
    //     `.map(BifReturn::Term)` so the shim's return type is uniform.
    //   - bare `Term` (is_result = false): wrap in `Ok(BifReturn::Term(...))`.
    let inner_call = if is_bif_return {
        // Already `Result<BifReturn, Exception>` -- no wrapping needed.
        raw_call
    } else if is_result {
        quote! { #raw_call.map(::dreamvm_error::BifReturn::Term) }
    } else {
        quote! { ::std::result::Result::Ok(::dreamvm_error::BifReturn::Term(#raw_call)) }
    };

    if wants_process {
        let table_ty = table_type.expect("wants_process implies a table type");
        let caller_ty = caller_type.expect("wants_process implies a caller type");
        let caller = caller_name.expect("wants_process implies caller_name");
        let table = table_name.expect("wants_process implies table_name");
        quote! {
            /// Per-registry shim (generated by `#[bif(wants_process = true)]`).
            ///
            /// Asserts arity, clones args out of the slice, and calls the
            /// inner function with the same caller / table borrow shape
            /// `PROCESS_BIF_REGISTRY` expects. The caller and table types
            /// are taken verbatim from the user's inner function signature.
            ///
            /// Returns `Result<BifReturn, Exception>`. When the inner function
            /// returns `Result<Term, Exception>` the `BifReturn::Term` wrapper
            /// is applied here (chunk 1). When it returns `Result<BifReturn,
            /// Exception>` directly (chunk 5 trapping BIFs) the result is
            /// forwarded unchanged.
            #[doc(hidden)]
            pub fn #shim_name(
                #caller: #caller_ty,
                args: &[::dreamvm_term::Term],
                #table: #table_ty,
            ) -> ::std::result::Result<
                ::dreamvm_error::BifReturn,
                ::dreamvm_error::Exception,
            > {
                debug_assert_eq!(
                    args.len(),
                    #arity as usize,
                    "BIF {} called with wrong argument count",
                    stringify!(#shim_name),
                );
                #inner_call
            }
        }
    } else {
        quote! {
            /// Per-registry shim (generated by `#[bif]`).
            ///
            /// Asserts arity, clones args out of the slice, and calls the
            /// inner function with the `&[Term] -> Result<BifReturn, Exception>`
            /// shape `BIF_REGISTRY` expects.
            ///
            /// Returns `Result<BifReturn, Exception>`. When the inner function
            /// returns `Result<Term, Exception>` the `BifReturn::Term` wrapper
            /// is applied here (chunk 1). When it returns `Result<BifReturn,
            /// Exception>` directly (chunk 5 trapping BIFs) the result is
            /// forwarded unchanged.
            #[doc(hidden)]
            pub fn #shim_name(
                args: &[::dreamvm_term::Term],
            ) -> ::std::result::Result<
                ::dreamvm_error::BifReturn,
                ::dreamvm_error::Exception,
            > {
                debug_assert_eq!(
                    args.len(),
                    #arity as usize,
                    "BIF {} called with wrong argument count",
                    stringify!(#shim_name),
                );
                #inner_call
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
    param_types: &[&Type],
    cost: &CostExpr,
) -> syn::Result<TokenStream2> {
    // Prefix each parameter name with `_` to suppress unused-variable warnings
    // in the common case where cost is a literal and the params are not
    // referenced in the body.
    let params: Vec<TokenStream2> = param_names
        .iter()
        .zip(param_types.iter())
        .map(|(name, ty)| {
            let prefixed = format_ident!("_{}", name);
            quote! { #prefixed: &#ty }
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

fn build_wrapper_fn(
    wrapper_name: &Ident,
    inner_name: &Ident,
    cost_fn_name: &Ident,
    param_names: &[Ident],
    arity: u32,
    is_result: bool,
    is_bif_return: bool,
) -> TokenStream2 {
    // Extract each argument from the `args` slice.
    // Term: !Copy -- must clone out of &[Term].
    let arg_extractions: Vec<TokenStream2> = (0..arity as usize)
        .map(|i| {
            let name = &param_names[i];
            quote! { let #name = args[#i].clone(); }
        })
        .collect();

    // References passed to the cost function (matching `_name` parameter names).
    let cost_args: Vec<TokenStream2> = param_names.iter().map(|n| quote! { &#n }).collect();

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

    let call_and_convert = if is_bif_return {
        // Inner fn returns `Result<BifReturn, Exception>`. The wrapper returns
        // `Term` (for the pool/JIT path). `BifReturn::Trap` and
        // `BifReturn::ApplyFunCall` cannot be surfaced through this synchronous
        // wrapper -- trapping/HO BIFs must go through the shim path (via
        // `BIF_REGISTRY`). Panic here to catch mis-routing.
        quote! {
            let __result = ::std::panic::catch_unwind(
                ::std::panic::AssertUnwindSafe(|| #inner_name(#(#param_names),*))
            );
            match __result {
                Ok(Ok(::dreamvm_error::BifReturn::Term(t))) => t,
                Ok(Ok(::dreamvm_error::BifReturn::Trap(_))) => {
                    panic!(
                        "trapping BIF called through pool wrapper -- \
                         trapping BIFs must be dispatched via BIF_REGISTRY shim"
                    );
                }
                Ok(Ok(::dreamvm_error::BifReturn::ApplyFunCall { .. })) => {
                    panic!(
                        "HO BIF returned ApplyFunCall through pool wrapper -- \
                         HO BIFs must be dispatched via the direct dispatch path"
                    );
                }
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
    } else if is_result {
        quote! {
            let __result = ::std::panic::catch_unwind(
                ::std::panic::AssertUnwindSafe(|| #inner_name(#(#param_names),*))
            );
            match __result {
                Ok(Ok(t)) => t,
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
        quote! {
            let __result = ::std::panic::catch_unwind(
                ::std::panic::AssertUnwindSafe(|| #inner_name(#(#param_names),*))
            );
            match __result {
                Ok(t) => t,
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
            #(#arg_extractions)*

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
    table_name: &Ident,
    table_type: &Type,
    arity: u32,
    is_result: bool,
    is_bif_return: bool,
) -> TokenStream2 {
    // Extract each Erlang argument from the `args` slice.
    let arg_extractions: Vec<TokenStream2> = (0..arity as usize)
        .map(|i| {
            let name = &erlang_param_names[i];
            quote! { let #name = args[#i].clone(); }
        })
        .collect();

    // References passed to the cost function.
    let cost_args: Vec<TokenStream2> = erlang_param_names.iter().map(|n| quote! { &#n }).collect();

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

    let call_and_convert = if is_bif_return {
        // Inner fn returns `Result<BifReturn, Exception>`. Same as normal wrapper
        // but `BifReturn::Trap` and `BifReturn::ApplyFunCall` cannot be surfaced
        // here -- panic to catch mis-routing.
        quote! {
            let __result = ::std::panic::catch_unwind(
                ::std::panic::AssertUnwindSafe(|| #inner_name(#(#inner_call_args),*))
            );
            match __result {
                Ok(Ok(::dreamvm_error::BifReturn::Term(t))) => t,
                Ok(Ok(::dreamvm_error::BifReturn::Trap(_))) => {
                    panic!(
                        "trapping BIF called through pool wrapper -- \
                         trapping BIFs must be dispatched via BIF_REGISTRY shim"
                    );
                }
                Ok(Ok(::dreamvm_error::BifReturn::ApplyFunCall { .. })) => {
                    panic!(
                        "HO BIF returned ApplyFunCall through pool wrapper -- \
                         HO BIFs must be dispatched via the direct dispatch path"
                    );
                }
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
    } else if is_result {
        quote! {
            let __result = ::std::panic::catch_unwind(
                ::std::panic::AssertUnwindSafe(|| #inner_name(#(#inner_call_args),*))
            );
            match __result {
                Ok(Ok(t)) => t,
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
        quote! {
            let __result = ::std::panic::catch_unwind(
                ::std::panic::AssertUnwindSafe(|| #inner_name(#(#inner_call_args),*))
            );
            match __result {
                Ok(t) => t,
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
            #(#arg_extractions)*

            let __raw_cost: u32 = #cost_fn_name(#(#cost_args),*);
            let __cost: u32 = __raw_cost
                .saturating_mul(P::COST_MULTIPLIER_NUMERATOR)
                .checked_div(P::COST_MULTIPLIER_DENOMINATOR)
                .unwrap_or(0);
            process.charge_reductions(__cost);

            #call_and_convert
        }
    }
}

// ---------------------------------------------------------------------------
// Return type introspection
// ---------------------------------------------------------------------------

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

/// Returns `true` if the return type is `Result<BifReturn, _>`.
///
/// Heuristic: checks that the outermost path segment is `Result` and the
/// first generic argument's path ends with `BifReturn`. Used in chunk 5 of
/// the trap-state-on-process refactor (task #4) to detect inner functions that
/// already produce the full `BifReturn` variant (including `Trap`) so the
/// shim does not double-wrap them with `.map(BifReturn::Term)`.
fn is_bif_return_result(ret: &ReturnType) -> bool {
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
    // First generic argument must be a path ending in `BifReturn`.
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
        .map(|seg| seg.ident == "BifReturn")
        .unwrap_or(false)
}
