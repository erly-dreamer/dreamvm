//! `dreamvm-bif-macro`: the `#[bif]` attribute macro for DREAM.
//!
//! Provides the canonical BIF authoring surface from v0.2 onward (ADR 0003).
//! Annotate a Rust function with `#[bif(...)]` to generate the BIF
//! dispatch wiring, reduction accounting, and panic isolation automatically.
//!
//! ## Usage
//!
//! ```rust,ignore
//! #[dreamvm_bif_macro::bif(module = "erlang", name = "+", arity = 2, cost = 1)]
//! fn bif_add(a: Term, b: Term) -> Result<Term, Exception> {
//!     // body
//! }
//! ```
//!
//! ## Generated code shape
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
//! ## Inventory registration (B3 integration)
//!
//! The macro does NOT generate `inventory::submit!` at A3. Inventory
//! registration requires a `BifRegistration` type defined in a runtime
//! crate. That type is introduced in `dreamvm-bif-erlang` as part of the
//! B3 rewrite. At B3, the macro will be extended to emit:
//!
//! ```text
//! inventory::submit! {
//!     ::dreamvm_bif_erlang::BifRegistration { module: "erlang", name: "+", arity: 2 }
//! }
//! ```
//!
//! This is a B3 concern because:
//! 1. The `BifRegistration` type does not exist yet (it lands with B3).
//! 2. `proc-macro` crates cannot export runtime types; the type must live
//!    in a non-proc-macro companion crate.
//! 3. The generated code references types in the consumer's context;
//!    `BifRegistration` will be at `::dreamvm_bif_erlang::BifRegistration`.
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
//! `crates/xtask/src/main.rs`. Runtime types (`dreamvm-term`, `dreamvm-interp`,
//! etc.) are referenced only in generated token streams, not as Cargo
//! dependencies of this crate.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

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
/// `dreamvm-error`, and `erly-symbols` as dependencies. The macro generates
/// code that references types from those crates by absolute path.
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
}

fn parse_bif_args(attr: TokenStream2) -> syn::Result<BifArgs> {
    let parser = Punctuated::<Meta, Token![,]>::parse_terminated;
    let metas = parser.parse2(attr)?;

    let mut module: Option<String> = None;
    let mut name: Option<String> = None;
    let mut arity: Option<u32> = None;
    let mut cost: Option<CostExpr> = None;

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
                    other => {
                        return Err(syn::Error::new_spanned(
                            path,
                            format!("unknown #[bif] key `{other}`"),
                        ));
                    }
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
    })
}

// ---------------------------------------------------------------------------
// Macro expansion
// ---------------------------------------------------------------------------

fn expand_bif(attr: TokenStream2, user_fn: ItemFn) -> syn::Result<TokenStream2> {
    let args = parse_bif_args(attr)?;

    // Validate arity against the Rust function's parameter count.
    let param_count = user_fn.sig.inputs.len() as u32;
    if param_count != args.arity {
        return Err(syn::Error::new_spanned(
            &user_fn.sig,
            format!(
                "#[bif(arity = {})] but function has {} parameter(s)",
                args.arity, param_count
            ),
        ));
    }

    // Collect parameter names (or synthesise argN for complex patterns).
    let mut param_names: Vec<Ident> = Vec::new();
    for (i, input) in user_fn.sig.inputs.iter().enumerate() {
        match input {
            FnArg::Typed(pat_type) => match pat_type.pat.as_ref() {
                Pat::Ident(PatIdent { ident, .. }) => param_names.push(ident.clone()),
                _ => param_names.push(format_ident!("arg{}", i)),
            },
            FnArg::Receiver(r) => {
                return Err(syn::Error::new_spanned(
                    r,
                    "#[bif] functions must not have a self receiver",
                ));
            }
        }
    }

    // Collect parameter types for the cost function signature.
    let param_types: Vec<&Type> = user_fn
        .sig
        .inputs
        .iter()
        .map(|input| match input {
            FnArg::Typed(pt) => &*pt.ty,
            FnArg::Receiver(_) => unreachable!(),
        })
        .collect();

    let orig_name = &user_fn.sig.ident;
    let inner_name = format_ident!("{}_inner", orig_name);
    let wrapper_name = format_ident!("{}_bif", orig_name);
    let cost_fn_name = format_ident!("{}_cost", orig_name);

    let inner_fn = build_inner_fn(&user_fn, &inner_name);
    let cost_fn = build_cost_fn(&cost_fn_name, &param_names, &param_types, &args.cost)?;

    let is_result = is_result_return(&user_fn.sig.output);
    let wrapper_fn = build_wrapper_fn(
        &wrapper_name,
        &inner_name,
        &cost_fn_name,
        &param_names,
        args.arity,
        is_result,
    );

    // Metadata constants for the MFA triple. Useful for introspection and
    // for the B3-era inventory registration that will be added when
    // BifRegistration is defined in dreamvm-bif-erlang.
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

    Ok(quote! {
        #inner_fn
        #cost_fn
        #wrapper_fn
        #metadata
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

    quote! {
        #(#attrs)*
        #vis #asyncness fn #inner_name #generics (#inputs) #ret
        #block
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

    let call_and_convert = if is_result {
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
