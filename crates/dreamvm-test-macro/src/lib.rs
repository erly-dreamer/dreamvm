//! Remove repeated VM setup from synchronous DREAM tests.
//!
//! `#[dreamvm_test::test]` is an attribute re-exported by the `dreamvm-test`
//! crate. Each annotated test receives a fresh `&mut Vm`, `&mut LiveVm`, or
//! `&mut SimVm` and runs as an ordinary `#[test]`, so a suite does not repeat
//! the same VM construction or deterministic seed loop in every body.
//!
//! # Quick start
//!
//! ```ignore
//! use dreamvm_test::{LiveVm, OwnedTerm, SimVm, Vm};
//!
//! #[dreamvm_test::test]
//! fn minimal_fixture(vm: &mut Vm) {
//!     vm.load_beam(BYTES).unwrap();
//!     let out = vm.call("m", "f", &[]).unwrap();
//!     assert_eq!(vm.decode::<i64>(&out).unwrap(), 42);
//! }
//!
//! #[dreamvm_test::test(otp)]
//! fn with_otp_code_path(vm: &mut LiveVm) -> Result<(), dreamvm_test::TestVmError> {
//!     let sum = vm.eval_erl("lists:sum([20, 22]).", std::time::Duration::from_secs(2))?;
//!     assert_eq!(sum.decode::<i64>()?, 42);
//!     Ok(())
//! }
//!
//! #[dreamvm_test::test(sim, schedulers = 4, seeds = 8)]
//! fn schedule_invariant(sim: &mut SimVm) -> i64 {
//!     sim.load_beam(BYTES).unwrap();
//!     sim.call::<i64, i64>("m", "f", &[16], 10_000).unwrap()
//! }
//! ```
//!
//! # Supported options
//!
//! - No arguments: minimal runtime (`Vm::new()`, `LiveVm::new()`, or default
//!   simulated schedulers and seeds on `SimVm`).
//! - `otp`: discovered OTP code path (`Vm::boot_test_otp` /
//!   `LiveVm::boot_test_otp`).
//! - `elixir`: discovered OTP and Elixir code path (`Vm::boot_test_elixir` /
//!   `LiveVm::boot_test_elixir`).
//! - `sim`, `schedulers = N` (1 to 1024), `seeds = K`: deterministic
//!   multi-seed execution on `&mut SimVm`. Return `()` for assertion-only
//!   bodies. Any other return type must be a `Result<T, E>` (or an alias of
//!   one): an `Err` fails the test, and the `Ok` values are asserted equal
//!   across seeds. Add `value` to compare a non-`Result` return
//!   `T: PartialEq + Debug` across seeds instead.
//!
//! The generated function replaces the original: a `&mut Vm`/`&mut LiveVm`
//! body runs in a closure, and a `&mut SimVm` body becomes a local function
//! of the same name that the harness calls once per seed.
//!
//! `#[should_panic]` is accepted only on a plain `&mut Vm` test. VM setup and
//! seed replay run outside the body, so a panic there would satisfy it.
//!
//! # Main entry points
//!
//! - [`test`]: the `#[dreamvm_test::test]` attribute.
//!
//! # Related crates
//!
//! - `dreamvm-test`: re-exports this attribute as `dreamvm_test::test` and
//!   provides the `Vm`, `LiveVm`, `SimVm`, and fixture infrastructure the
//!   generated test drives.
//!
//! # Limitations
//!
//! This is a compile-time proc-macro crate: it owns syntax parsing, signature
//! validation, and expansion. VM behavior, fixtures, OTP discovery, and test
//! error reporting belong to `dreamvm-test`. Use a normal `#[test]` (or
//! `#[tokio::test]`) when a test needs an async body or custom construction.

use proc_macro::TokenStream;
use proc_macro_crate::{FoundCrate, crate_name};
use proc_macro2::Span;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::{FnArg, Ident, ItemFn, LitInt, Pat, ReturnType, Token, Type, parse_macro_input};

const DEFAULT_SIM_SCHEDULERS: usize = 4;
const DEFAULT_SIM_SEEDS: usize = 4;
/// Largest scheduler count the simulation honors; larger requests would be
/// silently reduced, so they are rejected here and by `SimVm::new`.
const MAX_SIM_SCHEDULERS: usize = 1024;

/// Give a synchronous test function a fresh `&mut Vm`, `&mut LiveVm`, or
/// multi-seed `&mut SimVm`.
///
/// Supports optional environment and simulation selectors:
///
/// - `#[dreamvm_test::test]` on `&mut Vm`, `&mut LiveVm`, or `&mut SimVm`
/// - `#[dreamvm_test::test(otp)]` on `&mut Vm` or `&mut LiveVm`
/// - `#[dreamvm_test::test(elixir)]` on `&mut Vm` or `&mut LiveVm`
/// - `#[dreamvm_test::test(sim)]`, `#[dreamvm_test::test(sim, schedulers = N, seeds = K)]`
///   (or `schedulers = N` / `seeds = K` directly) on `&mut SimVm`
///
/// Invalid parameter types, incompatible options, zero counts, or unsupported
/// function modifiers produce spanned compile errors.
#[proc_macro_attribute]
pub fn test(attr: TokenStream, item: TokenStream) -> TokenStream {
    let args = parse_macro_input!(attr as TestArgs);
    let func = parse_macro_input!(item as ItemFn);
    expand(args, func)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EnvMode {
    Otp,
    Elixir,
    Sim,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetKind {
    Vm,
    LiveVm,
    SimVm,
}

#[derive(Clone, Debug, Default)]
struct TestArgs {
    mode: Option<(EnvMode, Span)>,
    schedulers: Option<(usize, Span)>,
    seeds: Option<(usize, Span)>,
    value: Option<Span>,
}

enum TestArgItem {
    Value(Span),
    Mode(EnvMode, Span),
    Schedulers(usize, Span),
    Seeds(usize, Span),
}

impl Parse for TestArgItem {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let ident: Ident = input.parse()?;
        let name = ident.to_string();
        if input.peek(Token![=]) {
            let _eq: Token![=] = input.parse()?;
            let lit: LitInt = input.parse()?;
            let value = lit.base10_parse::<usize>().map_err(|_| {
                syn::Error::new(
                    lit.span(),
                    format!("`{name}` expects a positive integer literal"),
                )
            })?;
            if value == 0 {
                return Err(syn::Error::new(
                    lit.span(),
                    format!("`{name}` must be at least 1"),
                ));
            }
            match name.as_str() {
                "schedulers" if value > MAX_SIM_SCHEDULERS => Err(syn::Error::new(
                    lit.span(),
                    format!("`schedulers` must be at most {MAX_SIM_SCHEDULERS}"),
                )),
                "schedulers" => Ok(Self::Schedulers(value, ident.span())),
                "seeds" => Ok(Self::Seeds(value, ident.span())),
                _ => Err(syn::Error::new(
                    ident.span(),
                    format!(
                        "unknown #[dreamvm_test::test] key `{name}`; expected `schedulers` or `seeds`"
                    ),
                )),
            }
        } else {
            let mode = match name.as_str() {
                "otp" => EnvMode::Otp,
                "elixir" => EnvMode::Elixir,
                "sim" => EnvMode::Sim,
                "value" => return Ok(Self::Value(ident.span())),
                _ => {
                    return Err(syn::Error::new(
                        ident.span(),
                        format!(
                            "unknown #[dreamvm_test::test] option `{name}`; expected one of \
                             `otp`, `elixir`, `sim`, `value`, `schedulers = N`, or `seeds = K`"
                        ),
                    ));
                }
            };
            Ok(Self::Mode(mode, ident.span()))
        }
    }
}

impl Parse for TestArgs {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let mut args = Self::default();
        if input.is_empty() {
            return Ok(args);
        }
        let items = Punctuated::<TestArgItem, Token![,]>::parse_terminated(input)?;
        for item in items {
            match item {
                TestArgItem::Value(span) => {
                    if args.value.is_some() {
                        return Err(syn::Error::new(
                            span,
                            "duplicate `value` option in #[dreamvm_test::test]",
                        ));
                    }
                    args.value = Some(span);
                }
                TestArgItem::Mode(mode, span) => {
                    if args.mode.is_some() {
                        return Err(syn::Error::new(
                            span,
                            "#[dreamvm_test::test] accepts at most one environment or mode selector",
                        ));
                    }
                    args.mode = Some((mode, span));
                }
                TestArgItem::Schedulers(value, span) => {
                    if args.schedulers.is_some() {
                        return Err(syn::Error::new(
                            span,
                            "duplicate `schedulers` option in #[dreamvm_test::test]",
                        ));
                    }
                    args.schedulers = Some((value, span));
                }
                TestArgItem::Seeds(value, span) => {
                    if args.seeds.is_some() {
                        return Err(syn::Error::new(
                            span,
                            "duplicate `seeds` option in #[dreamvm_test::test]",
                        ));
                    }
                    args.seeds = Some((value, span));
                }
            }
        }
        Ok(args)
    }
}

fn expand(args: TestArgs, func: ItemFn) -> Result<proc_macro2::TokenStream, syn::Error> {
    let sig = &func.sig;

    if sig.asyncness.is_some() {
        return Err(syn::Error::new(
            sig.fn_token.span(),
            "#[dreamvm_test::test] does not support `async fn`; the test VM \
             owns its own runtime and drives calls synchronously",
        ));
    }

    if sig.constness.is_some()
        || sig.unsafety.is_some()
        || sig.abi.is_some()
        || sig.variadic.is_some()
        || !sig.generics.params.is_empty()
        || sig.generics.where_clause.is_some()
    {
        return Err(syn::Error::new(
            sig.fn_token.span(),
            "#[dreamvm_test::test] requires an ordinary, non-generic Rust function",
        ));
    }

    let (target, vm_pat, vm_ty) = match sig.inputs.len() {
        1 => match &sig.inputs[0] {
            FnArg::Typed(pat) => {
                let target = classify_vm_type(&pat.ty)?;
                let ty = (*pat.ty).clone();
                let pat = match &*pat.pat {
                    Pat::Ident(_) | Pat::Wild(_) => (*pat.pat).clone(),
                    other => {
                        return Err(syn::Error::new(
                            other.span(),
                            "#[dreamvm_test::test] wants a simple binding, e.g. \
                             `fn t(vm: &mut Vm)`",
                        ));
                    }
                };
                (target, pat, ty)
            }
            FnArg::Receiver(recv) => {
                return Err(syn::Error::new(
                    recv.span(),
                    "#[dreamvm_test::test] cannot be used on a method",
                ));
            }
        },
        _ => {
            return Err(syn::Error::new(
                sig.paren_token.span.join(),
                "#[dreamvm_test::test] wants exactly one parameter: `&mut Vm`, \
                 `&mut LiveVm`, or `&mut SimVm`",
            ));
        }
    };

    check_should_panic(&func.attrs, target, args.mode.map(|(mode, _)| mode))?;
    let facade = facade_path();

    let attrs = &func.attrs;
    let vis = &func.vis;
    let ident = &sig.ident;
    let output = &sig.output;
    let block = &func.block;

    match target {
        TargetKind::Vm | TargetKind::LiveVm => {
            if let Some((_, span)) = args.schedulers {
                return Err(syn::Error::new(
                    span,
                    "`schedulers` is only valid with a `&mut SimVm` parameter",
                ));
            }
            if let Some((_, span)) = args.seeds {
                return Err(syn::Error::new(
                    span,
                    "`seeds` is only valid with a `&mut SimVm` parameter",
                ));
            }
            if let Some(span) = args.value {
                return Err(syn::Error::new(
                    span,
                    "`value` is only valid with a `&mut SimVm` parameter",
                ));
            }
            let boot_fn = match args.mode {
                None => quote! { boot_test },
                Some((EnvMode::Otp, _)) => quote! { boot_test_otp },
                Some((EnvMode::Elixir, _)) => quote! { boot_test_elixir },
                Some((EnvMode::Sim, span)) => {
                    return Err(syn::Error::new(
                        span,
                        "`sim` requires a `&mut SimVm` parameter",
                    ));
                }
            };
            let target_type = match target {
                TargetKind::Vm => quote! { Vm },
                TargetKind::LiveVm => quote! { LiveVm },
                TargetKind::SimVm => unreachable!(),
            };
            Ok(quote! {
                #[test]
                #(#attrs)*
                #vis fn #ident() #output {
                    #facade::#target_type::#boot_fn(|#vm_pat: #vm_ty| #block)
                }
            })
        }
        TargetKind::SimVm => {
            if let Some((mode, span)) = args.mode
                && mode != EnvMode::Sim
            {
                return Err(syn::Error::new(
                    span,
                    "OTP/Elixir environment selectors are not supported with `&mut SimVm`; \
                     use `&mut Vm` or `&mut LiveVm`, or use `sim` with `&mut SimVm`",
                ));
            }
            let schedulers = args.schedulers.map_or(DEFAULT_SIM_SCHEDULERS, |(n, _)| n);
            let seeds = args.seeds.map_or(DEFAULT_SIM_SEEDS, |(n, _)| n);

            // The body becomes a local function so its return type sits in
            // function position, where `impl Trait` is legal and the name
            // stays callable. The outer libtest item always returns `()`.
            let unit = is_unit_return(output);
            if let (Some(span), true) = (args.value, unit) {
                return Err(syn::Error::new(
                    span,
                    "`value` needs a non-unit return type to compare across seeds",
                ));
            }
            let body = quote! { fn #ident(#vm_pat: #vm_ty) #output #block };
            let driver = if unit {
                quote! { #facade::SimVm::boot_test(#schedulers, #seeds, #ident); }
            } else if args.value.is_some() {
                quote! { let _ = #facade::SimVm::boot_test_value(#schedulers, #seeds, #ident); }
            } else {
                quote! {
                    #facade::SimVm::boot_test_result(#schedulers, #seeds, #ident)
                        .expect("simulated test returned Err");
                }
            };
            Ok(quote! {
                #[test]
                #(#attrs)*
                #vis fn #ident() {
                    #body
                    #driver
                }
            })
        }
    }
}

/// Path of the `dreamvm-test` facade as the consuming crate spells it, so a
/// renamed Cargo dependency still resolves.
fn facade_path() -> proc_macro2::TokenStream {
    facade_path_for(crate_name("dreamvm-test").ok())
}

fn facade_path_for(found: Option<FoundCrate>) -> proc_macro2::TokenStream {
    let name = match found {
        Some(FoundCrate::Name(name)) => name,
        Some(FoundCrate::Itself) | None => "dreamvm_test".to_owned(),
    };
    let ident =
        syn::parse_str::<Ident>(&name).unwrap_or_else(|_| Ident::new_raw(&name, Span::call_site()));
    quote!(::#ident)
}

/// `should_panic` applies to the outer libtest item, so it cannot tell a panic
/// in VM setup (or an aborted seed replay) from the assertion under test. Only
/// the stateless `Vm`, which has no setup that can panic, accepts it.
fn check_should_panic(
    attrs: &[syn::Attribute],
    target: TargetKind,
    mode: Option<EnvMode>,
) -> syn::Result<()> {
    let Some(attr) = attrs.iter().find(|a| a.path().is_ident("should_panic")) else {
        return Ok(());
    };
    if target == TargetKind::Vm && mode.is_none() {
        return Ok(());
    }
    Err(syn::Error::new(
        attr.span(),
        "`#[should_panic]` is not supported here: VM setup (or a simulated seed replay) \
         runs outside the test body, and a panic there would satisfy it. Use it on a \
         plain `&mut Vm` test, or assert the failure inside the body, e.g. with \
         `std::panic::catch_unwind`",
    ))
}

fn is_unit_return(output: &ReturnType) -> bool {
    match output {
        ReturnType::Default => true,
        ReturnType::Type(_, ty) => matches!(ty.as_ref(), Type::Tuple(t) if t.elems.is_empty()),
    }
}

fn classify_vm_type(ty: &Type) -> Result<TargetKind, syn::Error> {
    let Type::Reference(reference) = ty else {
        return Err(vm_type_error(ty));
    };
    // The harness owns the VM it passes and keeps it alive for the test body
    // only, so an explicit lifetime such as `'static` can never be supplied
    // and would only surface later as a closure type error. `&'_` behaves
    // like elision; any named lifetime is rejected here instead.
    if let Some(lifetime) = &reference.lifetime
        && lifetime.ident != "_"
    {
        return Err(syn::Error::new(
            lifetime.span(),
            "#[dreamvm_test::test] passes a VM it owns for this test body only, so the \
             parameter cannot borrow for an explicit lifetime; write it with an \
             elided lifetime, e.g. `fn t(vm: &mut Vm)`",
        ));
    }
    if reference.mutability.is_none() {
        return Err(vm_type_error(ty));
    }
    let Type::Path(path) = &*reference.elem else {
        return Err(vm_type_error(ty));
    };
    let Some(last) = path.path.segments.last() else {
        return Err(vm_type_error(ty));
    };
    if !last.arguments.is_empty() {
        return Err(vm_type_error(ty));
    }
    match last.ident.to_string().as_str() {
        "Vm" => Ok(TargetKind::Vm),
        "LiveVm" => Ok(TargetKind::LiveVm),
        "SimVm" => Ok(TargetKind::SimVm),
        _ => Err(vm_type_error(ty)),
    }
}

fn vm_type_error(ty: &Type) -> syn::Error {
    syn::Error::new(
        ty.span(),
        "#[dreamvm_test::test] expects one `&mut Vm`, `&mut LiveVm`, or `&mut SimVm` parameter",
    )
}

#[cfg(test)]
mod tests {
    use super::{TestArgs, expand};
    use syn::{ItemFn, parse_quote};

    #[test]
    fn accepts_qualified_mutable_vm_path() {
        let args: TestArgs = parse_quote!();
        let item: ItemFn = parse_quote! {
            fn works(vm: &mut dreamvm_test::Vm) {
                let _ = vm;
            }
        };
        let tokens = expand(args, item)
            .expect("qualified Vm expands")
            .to_string();
        assert!(tokens.contains("Vm :: boot_test"), "{tokens}");
    }

    #[test]
    fn expands_otp_and_elixir_modes_for_vm_and_live_vm() {
        let cases: &[(TestArgs, ItemFn, &str)] = &[
            (
                parse_quote!(otp),
                parse_quote!(
                    fn t(vm: &mut Vm) -> Result<(), E> {
                        Ok(())
                    }
                ),
                "Vm :: boot_test_otp",
            ),
            (
                parse_quote!(elixir),
                parse_quote!(
                    fn t(vm: &mut LiveVm) {
                        let _ = vm;
                    }
                ),
                "LiveVm :: boot_test_elixir",
            ),
        ];
        for (args, item, expected) in cases {
            let tokens = expand(args.clone(), item.clone())
                .expect("mode must expand")
                .to_string();
            assert!(
                tokens.contains(expected),
                "expected `{expected}` in `{tokens}`"
            );
        }
    }

    fn sim_tokens(args: TestArgs, item: ItemFn) -> String {
        expand(args, item).expect("sim test expands").to_string()
    }

    #[test]
    fn sim_return_mode_follows_the_explicit_option_not_the_type_name() {
        let unit = sim_tokens(
            parse_quote!(sim, schedulers = 2, seeds = 5),
            parse_quote!(
                fn t(sim: &mut SimVm) {}
            ),
        );
        assert!(unit.contains("boot_test (2usize , 5usize , t)"), "{unit}");

        // No `value` option: any non-unit return is a fallible outcome, whatever
        // it is spelled, so an alias of `Result` cannot hide an `Err`.
        for ret in [
            parse_quote!(Result<i64, E>),
            parse_quote!(Outcome),
            parse_quote!(io::Result<i64>),
        ] {
            let ret: syn::Type = ret;
            let tokens = sim_tokens(
                TestArgs::default(),
                parse_quote!(
                    fn t(sim: &mut SimVm) -> #ret {
                        todo!()
                    }
                ),
            );
            assert!(tokens.contains("boot_test_result"), "{tokens}");
            assert!(
                tokens.contains("expect (\"simulated test returned Err\")"),
                "{tokens}"
            );
            assert!(!tokens.contains("boot_test_value"), "{tokens}");
        }

        // `value` compares outcomes, including a nominal type named `Result`.
        for ret in [parse_quote!(i64), parse_quote!(Result)] {
            let ret: syn::Type = ret;
            let tokens = sim_tokens(
                parse_quote!(value),
                parse_quote!(
                    fn t(sim: &mut SimVm) -> #ret {
                        todo!()
                    }
                ),
            );
            assert!(tokens.contains("boot_test_value"), "{tokens}");
            assert!(!tokens.contains("boot_test_result"), "{tokens}");
        }
    }

    #[test]
    fn sim_body_is_a_local_function_so_opaque_returns_stay_legal() {
        let tokens = sim_tokens(
            parse_quote!(value),
            parse_quote!(
                fn t(sim: &mut SimVm) -> Option<impl PartialEq + std::fmt::Debug + use<>> {
                    Some(1)
                }
            ),
        );
        assert!(
            tokens.contains("fn t (sim : & mut SimVm) -> Option < impl PartialEq"),
            "{tokens}"
        );
        assert!(!tokens.contains("| sim"), "no closure annotation: {tokens}");
    }

    #[test]
    fn rejects_value_without_a_comparable_sim_outcome() {
        let err = expand(
            parse_quote!(value),
            parse_quote!(
                fn t(sim: &mut SimVm) {}
            ),
        )
        .expect_err("value on a unit test");
        assert!(err.to_string().contains("non-unit"), "{err}");
        let err = expand(
            parse_quote!(value),
            parse_quote!(
                fn t(vm: &mut Vm) -> i64 {
                    1
                }
            ),
        )
        .expect_err("value on Vm");
        assert!(err.to_string().contains("SimVm"), "{err}");
        assert!(syn::parse_str::<TestArgs>("value, value").is_err());
    }

    #[test]
    fn rejects_invalid_mode_and_parameter_combinations() {
        let err = expand(
            parse_quote!(otp),
            parse_quote!(
                fn bad(sim: &mut SimVm) {
                    let _ = sim;
                }
            ),
        )
        .expect_err("otp on SimVm must fail");
        assert!(err.to_string().contains("SimVm"), "{err}");

        let err = expand(
            parse_quote!(sim),
            parse_quote!(
                fn bad(vm: &mut Vm) {
                    let _ = vm;
                }
            ),
        )
        .expect_err("sim on Vm must fail");
        assert!(err.to_string().contains("SimVm"), "{err}");

        let err = expand(
            parse_quote!(schedulers = 2),
            parse_quote!(
                fn bad(vm: &mut LiveVm) {
                    let _ = vm;
                }
            ),
        )
        .expect_err("schedulers on LiveVm must fail");
        assert!(err.to_string().contains("schedulers"), "{err}");
    }

    #[test]
    fn rejects_zero_counts_and_unknown_or_duplicate_options() {
        assert!(syn::parse_str::<TestArgs>("schedulers = 0").is_err());
        assert!(syn::parse_str::<TestArgs>("seeds = 0").is_err());
        assert!(syn::parse_str::<TestArgs>("otp, elixir").is_err());
        assert!(syn::parse_str::<TestArgs>("seeds = 2, seeds = 3").is_err());
        assert!(syn::parse_str::<TestArgs>("bogus").is_err());
        assert!(syn::parse_str::<TestArgs>("bogus = 1").is_err());
    }

    #[test]
    fn rejects_a_parameter_that_only_happens_to_be_replaced_by_the_expansion() {
        let item: ItemFn = parse_quote! {
            fn wrong(value: usize) {
                let _ = value;
            }
        };
        let error =
            expand(TestArgs::default(), item).expect_err("a non-VM parameter must be rejected");
        assert_eq!(
            error.to_string(),
            "#[dreamvm_test::test] expects one `&mut Vm`, `&mut LiveVm`, or `&mut SimVm` parameter"
        );
    }

    #[test]
    fn rejects_an_immutable_vm_reference() {
        let item: ItemFn = parse_quote! {
            fn wrong(vm: &Vm) {
                let _ = vm;
            }
        };
        assert!(expand(TestArgs::default(), item).is_err());
    }

    #[test]
    fn rejects_a_named_vm_reference_lifetime_at_signature_validation() {
        let item: ItemFn = parse_quote! {
            fn wrong(vm: &'static mut Vm) {
                let _ = vm;
            }
        };
        let error = expand(TestArgs::default(), item)
            .expect_err("the harness cannot supply a VM borrowed for 'static");
        assert!(
            error.to_string().contains("elided lifetime"),
            "the diagnostic must name the lifetime fix, got: {error}"
        );
    }

    #[test]
    fn rejects_async_and_signature_modifiers_the_expansion_cannot_preserve() {
        let async_item: ItemFn = parse_quote! {
            async fn wrong(vm: &mut Vm) {
                let _ = vm;
            }
        };
        assert!(expand(TestArgs::default(), async_item).is_err());

        let item: ItemFn = parse_quote! {
            unsafe fn wrong<T>(vm: &mut Vm) where T: Clone {
                let _ = vm;
            }
        };
        let error =
            expand(TestArgs::default(), item).expect_err("unsupported modifiers must be rejected");
        assert_eq!(
            error.to_string(),
            "#[dreamvm_test::test] requires an ordinary, non-generic Rust function"
        );
    }

    #[test]
    fn rejects_scheduler_counts_the_simulation_would_reduce() {
        assert!(syn::parse_str::<TestArgs>("schedulers = 1024").is_ok());
        let err = syn::parse_str::<TestArgs>("schedulers = 1025").expect_err("above the cap");
        assert!(err.to_string().contains("at most 1024"), "{err}");
    }

    #[test]
    fn rejects_should_panic_that_cannot_tell_setup_from_the_body() {
        for (args, item) in [
            (
                TestArgs::default(),
                parse_quote!(
                    #[should_panic]
                    fn t(vm: &mut LiveVm) {}
                ),
            ),
            (
                parse_quote!(otp),
                parse_quote!(
                    #[should_panic]
                    fn t(vm: &mut Vm) {}
                ),
            ),
        ] {
            let err = expand(args, item).expect_err("bare should_panic must fail");
            assert!(err.to_string().contains("should_panic"), "{err}");
        }
        for item in [
            parse_quote!(
                #[should_panic(expected = "boom")]
                fn t(sim: &mut SimVm) {}
            ),
            parse_quote!(
                #[should_panic]
                fn t(sim: &mut SimVm) {}
            ),
        ] {
            let err = expand(TestArgs::default(), item).expect_err("should_panic on SimVm");
            assert!(err.to_string().contains("should_panic"), "{err}");
        }
        for (args, item) in [
            (
                parse_quote!(otp),
                parse_quote!(
                    #[should_panic(expected = "")]
                    fn t(vm: &mut Vm) {}
                ),
            ),
            (
                parse_quote!(elixir),
                parse_quote!(
                    #[should_panic(expected = "boom")]
                    fn t(vm: &mut LiveVm) {}
                ),
            ),
            (
                TestArgs::default(),
                parse_quote!(
                    #[should_panic(expected = "boom")]
                    fn t(vm: &mut LiveVm) {}
                ),
            ),
        ] {
            expand(args, item).expect_err("outer should_panic cannot see past setup");
        }
        for attr in [
            parse_quote!(#[should_panic]),
            parse_quote!(#[should_panic(expected = "boom")]),
        ] {
            let attr: syn::Attribute = attr;
            expand(
                TestArgs::default(),
                parse_quote!(
                    #attr
                    fn t(vm: &mut Vm) {}
                ),
            )
            .expect("stateless Vm has no setup that can panic");
        }
    }
}
