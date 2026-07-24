//! Write Rustler NIFs that compile and run on both stock BEAM and DREAM from
//! one source.
//!
//! `#[nif]` rewrites a Rustler NIF into a DREAM `#[bif]`, `init!` binds the
//! BEAM module once at the crate root, and Rustler's product and enum derives
//! generate ordinary `Encoder` and `Decoder` implementations. Each macro emits
//! ordinary DREAM constructs under Rustler's names, so a Rustler crate whose
//! Cargo dependency points at the DREAM shim compiles without source changes.
//!
//! # Quick start
//!
//! ```ignore
//! #[rustler::nif]
//! fn add(left: i64, right: i64) -> i64 {
//!     left + right
//! }
//!
//! #[derive(rustler::NifMap)]
//! struct Point { x: i64, y: i64 }
//!
//! rustler::init!("Elixir.MyApp.Nif");
//! ```
//!
//! # Background: Rustler NIF portability
//!
//! Rustler is the Rust crate for writing BEAM NIFs against stock OTP. DREAM
//! ships the same source-level surface by redirecting the `rustler` Cargo
//! dependency to a compatibility shim. These macros are the proc-macro half of
//! that shim: they accept Rustler's attribute and derive spellings and expand
//! to DREAM's native `#[bif]` and codec implementations. One Rustler source
//! file then builds and runs unchanged on stock BEAM, where real Rustler loads
//! a compiled `.so`, and on DREAM, where the lowered `#[bif]`s are compiled
//! into the build.
//!
//! The pairing rests on a Rustler crate being one BEAM module per crate.
//! `init!("Mod")` defines a crate-root `const __DREAM_RUSTLER_MODULE`, and each
//! `#[nif]`-lowered `#[bif]` reads the module from that const via the
//! const-path `module = crate::__DREAM_RUSTLER_MODULE` form.
//!
//! # Main entry points
//!
//! - [`nif`]: lower a `#[rustler::nif]` function to a DREAM `#[bif]`.
//! - [`resource_impl`]: declare a Rustler resource type for registration.
//! - [`init`]: bind the BEAM module and register the load entry once per crate.
//! - [`NifMap`], [`NifTuple`], [`NifRecord`], [`NifStruct`], [`NifException`]:
//!   product-shape derives.
//! - [`NifUnitEnum`], [`NifTaggedEnum`], [`NifUntaggedEnum`]: enum derives.
//!
//! # Related crates
//!
//! - `dreamvm-rustler-shim` (published as `rustler`): the facade crate that
//!   re-exports these macros and the runtime types (`Term`, `Env`, `Atom`,
//!   `Encoder`, `Decoder`) the generated code references. Application crates
//!   depend on `rustler`, not on this proc-macro crate directly.
//!
//! # Stance
//!
//! This is a proc-macro crate: it runs at Rust build time and emits code that
//! references `::rustler::...` paths only. It carries no runtime and defines
//! no feature flags. The generated `#[bif]` registrations and codec impls are
//! ordinary DREAM constructs; the macro layer is a source-compatible
//! preprocessor over Rustler's attribute and derive names.

extern crate proc_macro;

mod context;
mod encode_decode_templates;
mod ex_struct;
mod map;
mod record;
mod tagged_enum;
mod tuple;
mod unit_enum;
mod untagged_enum;

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{quote, quote_spanned};
use std::collections::HashSet;
use syn::parse::{Parse, ParseStream, Parser};
use syn::punctuated::Punctuated;
use syn::spanned::Spanned;
use syn::visit_mut::{self, VisitMut};
use syn::{
    Expr, ExprArray, ExprLit, FnArg, Ident, ImplItem, ItemFn, ItemImpl, Lit, LitBool, LitStr, Meta,
    MetaNameValue, Pat, ReturnType, Token, Type, parse_macro_input, parse_quote,
};

/// The crate-root const `init!` defines and `#[nif]` reads. A single value per
/// crate (one Rustler module per crate), so the module binds once.
const MODULE_CONST: &str = "__DREAM_RUSTLER_MODULE";

#[derive(Debug)]
enum RustlerAttr {
    Encode,
    Decode,
    Module(String),
    Tag(String),
}

/// `#[rustler::nif]`: lower a Rustler NIF to a DREAM `#[bif]`.
///
/// Normal NIF bodies retain their source-level Rustler signature behind a
/// call-scoped codec boundary; dirty NIF bodies are unchanged. The module
/// comes from the crate-root const `init!` defines (via a const-path `#[bif]`
/// module); `name`, `arity`, and `cost` are derived by `#[bif]`. Supported
/// options mirror the Rustler common profile:
/// `name = "..."` (a BEAM name that is not the fn ident) and
/// `schedule = "Normal" | "DirtyCpu" | "DirtyIo"`. Repeated `name` and
/// `schedule` options use Rustler's last-value-wins behavior. The final
/// exported name must contain only non-control ASCII, matching Rustler 0.37.
/// Other Rustler attribute options are rejected with a clear error.
#[proc_macro_attribute]
pub fn nif(attr: TokenStream, item: TokenStream) -> TokenStream {
    let user_fn = parse_macro_input!(item as ItemFn);
    match lower_nif(attr.into(), user_fn) {
        Ok(ts) => ts.into(),
        Err(e) => e.to_compile_error().into(),
    }
}

/// `#[rustler::resource_impl]`: declare a registration-only resource type.
///
/// `register = false` leaves registration to `Env::register` in the load
/// callback. `name = "..."` overrides the default Rust type name. The emitted
/// inventory row remains keyed by both the `init!` module and declaring crate,
/// so it can only enter that exact module-generation transaction.
#[proc_macro_attribute]
pub fn resource_impl(attr: TokenStream, item: TokenStream) -> TokenStream {
    let mut register = true;
    let mut name: Option<LitStr> = None;
    let parser = syn::meta::parser(|meta| {
        if meta.path.is_ident("register") {
            register = meta.value()?.parse::<LitBool>()?.value;
            Ok(())
        } else if meta.path.is_ident("name") {
            name = Some(meta.value()?.parse()?);
            Ok(())
        } else {
            Err(meta.error("unsupported resource_impl attribute; expected `register` or `name`"))
        }
    });
    parse_macro_input!(attr with parser);

    let mut implementation = parse_macro_input!(item as ItemImpl);
    let Type::Path(type_path) = implementation.self_ty.as_ref() else {
        return syn::Error::new_spanned(
            &implementation.self_ty,
            "resource_impl can only be used on a concrete type",
        )
        .into_compile_error()
        .into();
    };
    let type_path = type_path.clone();

    let mut implemented = HashSet::new();
    let mut existing = HashSet::new();
    for item in &implementation.items {
        match item {
            ImplItem::Fn(function) => {
                implemented.insert(format!(
                    "IMPLEMENTS_{}",
                    function.sig.ident.to_string().to_uppercase()
                ));
            }
            ImplItem::Const(constant) => {
                existing.insert(constant.ident.to_string());
            }
            _ => {}
        }
    }
    for name in implemented.difference(&existing) {
        let ident = Ident::new(name, Span::call_site());
        implementation
            .items
            .push(parse_quote!(const #ident: bool = true;));
    }

    let registration = name.map_or_else(
        || quote!(::rustler::__private::resource_registration::<#type_path>()),
        |name| {
            quote!(
                ::rustler::__private::resource_registration::<#type_path>()
                    .with_name(#name)
            )
        },
    );
    let declaration = register.then(|| {
        let module_const = Ident::new(MODULE_CONST, Span::call_site());
        quote! {
            ::rustler::__private::inventory::submit! {
                ::rustler::__private::resources::NativeResourceDeclaration {
                    module: crate::#module_const,
                    native_impl: env!("CARGO_PKG_NAME"),
                    registration: #registration,
                }
            }
        }
    });

    quote!(
        #implementation
        #declaration
    )
    .into()
}

/// Derive Rustler's atom-keyed map codec for a named or unit struct.
#[proc_macro_derive(NifMap, attributes(rustler))]
pub fn nif_map(input: TokenStream) -> TokenStream {
    let ast = parse_macro_input!(input as syn::DeriveInput);
    map::transcoder_decorator(&ast)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive Rustler's fixed-arity tuple codec for a struct.
#[proc_macro_derive(NifTuple, attributes(rustler))]
pub fn nif_tuple(input: TokenStream) -> TokenStream {
    let ast = parse_macro_input!(input as syn::DeriveInput);
    tuple::transcoder_decorator(&ast)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive Rustler's tagged record codec for a struct.
#[proc_macro_derive(NifRecord, attributes(tag, rustler))]
pub fn nif_record(input: TokenStream) -> TokenStream {
    let ast = parse_macro_input!(input as syn::DeriveInput);
    record::transcoder_decorator(&ast)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive Rustler's Elixir struct codec for a named or unit struct.
#[proc_macro_derive(NifStruct, attributes(module, rustler))]
pub fn nif_struct(input: TokenStream) -> TokenStream {
    let ast = parse_macro_input!(input as syn::DeriveInput);
    ex_struct::transcoder_decorator(&ast, false)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive Rustler's Elixir exception-struct codec for a named or unit struct.
#[proc_macro_derive(NifException, attributes(module, rustler))]
pub fn nif_exception(input: TokenStream) -> TokenStream {
    let ast = parse_macro_input!(input as syn::DeriveInput);
    ex_struct::transcoder_decorator(&ast, true)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive Rustler's atom-union codec for an enum containing only unit variants.
#[proc_macro_derive(NifUnitEnum, attributes(rustler))]
pub fn nif_unit_enum(input: TokenStream) -> TokenStream {
    let ast = parse_macro_input!(input as syn::DeriveInput);
    unit_enum::transcoder_decorator(&ast)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive Rustler's atom/tuple codec for a mixed-shape enum.
#[proc_macro_derive(NifTaggedEnum, attributes(rustler))]
pub fn nif_tagged_enum(input: TokenStream) -> TokenStream {
    let ast = parse_macro_input!(input as syn::DeriveInput);
    tagged_enum::transcoder_decorator(&ast)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Derive Rustler's first-matching codec for a newtype-only enum.
#[proc_macro_derive(NifUntaggedEnum, attributes(rustler))]
pub fn nif_untagged_enum(input: TokenStream) -> TokenStream {
    let ast = parse_macro_input!(input as syn::DeriveInput);
    untagged_enum::transcoder_decorator(&ast)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn lower_nif(attr: TokenStream2, mut user_fn: ItemFn) -> syn::Result<TokenStream2> {
    let mut custom_name: Option<LitStr> = None;
    let mut schedule = RustlerSchedule::Normal;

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
                    "#[nif] options are `name = \"...\"` or `schedule = \"Normal\" | \"DirtyCpu\" | \"DirtyIo\"`",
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
                    custom_name = Some(s.clone());
                }
                "schedule" => {
                    let Lit::Str(s) = lit else {
                        return Err(syn::Error::new_spanned(
                            lit,
                            "schedule must be a string literal (\"Normal\", \"DirtyCpu\", or \"DirtyIo\")",
                        ));
                    };
                    schedule = match s.value().as_str() {
                        "Normal" => RustlerSchedule::Normal,
                        "DirtyCpu" => RustlerSchedule::DirtyCpu(s.clone()),
                        "DirtyIo" => RustlerSchedule::DirtyIo(s.clone()),
                        other => {
                            return Err(syn::Error::new_spanned(
                                lit,
                                format!(
                                    "unsupported Rustler schedule {other:?}; expected \"Normal\", \"DirtyCpu\", or \"DirtyIo\""
                                ),
                            ));
                        }
                    };
                }
                other => {
                    return Err(syn::Error::new_spanned(
                        path,
                        format!(
                            "unsupported Rustler #[nif] option `{other}` is rejected by the shim; \
                             supported Rustler 0.37 attribute options are `name` and `schedule`"
                        ),
                    ));
                }
            }
        }
    }

    // Rustler 0.37 validates the actual registration name after parsing every
    // option: the final explicit override, or the Rust function identifier if
    // no override exists. Preserve that ordering so an invalid earlier name
    // discarded by a valid final override never rejects the function.
    let (exported_name, exported_name_span) = custom_name.as_ref().map_or_else(
        || (user_fn.sig.ident.to_string(), user_fn.sig.ident.span()),
        |name| (name.value(), name.span()),
    );
    validate_nif_name(&exported_name, exported_name_span)?;

    let env_param = rustler_env_param(&user_fn)?;
    if schedule.is_dirty() {
        validate_dirty_atom_shape(&user_fn)?;
        validate_dirty_local_pid_shape(&user_fn)?;
        validate_dirty_resource_shape(&user_fn)?;
        lower_dirty_semantic_call(&mut user_fn, env_param.as_ref())?;
        // A Rustler dirty NIF is an ordinary function; DREAM's dirty `#[bif]`
        // body contract adds a trailing `token: CancelToken`. Synthesize and
        // ignore it: ignoring the token reproduces stock-BEAM run-to-completion
        // (a dirty NIF is not cancellable), so the dual run holds. Native
        // `#[bif]`s keep their own cancellation lever.
        append_ignored_cancel_token(&mut user_fn);
    } else {
        lower_normal_semantic_call(&mut user_fn, env_param.as_ref())?;
    }

    // Collapse repeated Rustler options only after parsing all of them:
    // Rustler 0.37 overwrites its stored name/schedule on every occurrence, so
    // only the final value reaches the generated NIF registration.
    let name_option = custom_name.map(|name| quote! { name = #name });
    let schedule_option = schedule
        .dream_schedule()
        .map(|schedule| quote! { schedule = #schedule });
    // Every normal Rustler NIF selects the Env registration pole, including a
    // source function that does not spell an Env parameter. The semantic codec
    // lowering injects EnvOps so decode/body/return share one arena; the BIF
    // macro also relies on this invariant when installing Rustler's normal
    // scheduler-thread query guard. Dirty calls use their worker-only guard.
    let env_option = (!schedule.is_dirty()).then(|| quote! { wants_env = true });
    // Rustler's source-compatible baseline is fixed at one reduction and must
    // never be silently replaced by DREAM-native calibration. The body owns
    // any additional live charge requested through consume_timeslice.
    let cost_options = [
        quote! { cost = 1 },
        quote! { charge_owner = "body" },
        quote! { __dreamvm_authoring = "rustler" },
    ];
    let extra = name_option
        .into_iter()
        .chain(schedule_option)
        .chain(env_option)
        .chain(cost_options);

    // The module is read from the crate-root const `init!` defines. The `bif`
    // attribute is named through the shim's `__private` re-export so it resolves
    // in a crate that only `use rustler::...`.
    let module_const = syn::Ident::new(MODULE_CONST, proc_macro2::Span::call_site());
    Ok(quote! {
        #[::rustler::__private::bif(module = crate::#module_const #(, #extra)*)]
        #user_fn
    })
}

/// Return the first Rustler `Env` parameter, rejecting every placement Rustler
/// itself rejects. `Env` is execution context and therefore not BEAM arity.
fn rustler_env_param(user_fn: &ItemFn) -> syn::Result<Option<(Pat, Type)>> {
    let mut found = None;
    for (index, input) in user_fn.sig.inputs.iter().enumerate() {
        let FnArg::Typed(param) = input else {
            continue;
        };
        if is_rustler_env_type(&param.ty) {
            if index != 0 || found.is_some() {
                return Err(syn::Error::new_spanned(
                    param,
                    "Env must be the first argument in NIF functions",
                ));
            }
            found = Some(((*param.pat).clone(), (*param.ty).clone()));
        }
    }
    Ok(found)
}

fn is_rustler_env_type(ty: &Type) -> bool {
    matches!(
        ty,
        Type::Path(path) if path.path.segments.last().is_some_and(|segment| segment.ident == "Env")
    )
}

fn type_contains_named_path(ty: &Type, names: &[&str]) -> bool {
    match ty {
        Type::Array(array) => type_contains_named_path(&array.elem, names),
        Type::BareFn(function) => {
            function
                .inputs
                .iter()
                .any(|input| type_contains_named_path(&input.ty, names))
                || matches!(&function.output, ReturnType::Type(_, ty) if type_contains_named_path(ty, names))
        }
        Type::Group(group) => type_contains_named_path(&group.elem, names),
        Type::Paren(paren) => type_contains_named_path(&paren.elem, names),
        Type::Path(path) => {
            path.path
                .segments
                .last()
                .is_some_and(|segment| names.iter().any(|name| segment.ident == *name))
                || path.path.segments.iter().any(|segment| {
                    matches!(
                    &segment.arguments,
                    syn::PathArguments::AngleBracketed(arguments)
                        if arguments.args.iter().any(|argument| match argument {
                            syn::GenericArgument::Type(ty) => type_contains_named_path(ty, names),
                            syn::GenericArgument::AssocType(binding) => {
                                type_contains_named_path(&binding.ty, names)
                            }
                            _ => false,
                        })
                    )
                })
        }
        Type::Ptr(pointer) => type_contains_named_path(&pointer.elem, names),
        Type::Reference(reference) => type_contains_named_path(&reference.elem, names),
        Type::Slice(slice) => type_contains_named_path(&slice.elem, names),
        Type::Tuple(tuple) => tuple
            .elems
            .iter()
            .any(|ty| type_contains_named_path(ty, names)),
        _ => false,
    }
}

/// Reject `Atom` values on dirty call signatures. A dirty worker has no live
/// VM atom-admission capability, so canonical host identity alone cannot charge
/// a particular VM's atom quota.
fn validate_dirty_atom_shape(user_fn: &ItemFn) -> syn::Result<()> {
    for input in &user_fn.sig.inputs {
        let FnArg::Typed(param) = input else {
            continue;
        };
        if is_rustler_env_type(&param.ty) {
            continue;
        }
        if type_contains_named_path(&param.ty, &["Atom"]) {
            return Err(syn::Error::new_spanned(
                &param.ty,
                "dirty Rustler Atom arguments require DREAM's owned dirty VM atom-admission capability; use `schedule = \"Normal\"` for now",
            ));
        }
    }

    if let ReturnType::Type(_, ty) = &user_fn.sig.output
        && (type_contains_named_path(ty, &["Atom"]) || is_rustler_error_type(ty))
    {
        return Err(syn::Error::new_spanned(
            &user_fn.sig.output,
            "dirty Rustler Atom/Error returns require DREAM's owned dirty VM atom-admission capability; return an infallible scalar/owned value or use `schedule = \"Normal\"` for now",
        ));
    }
    Ok(())
}

/// Reject `LocalPid` values on dirty call signatures. A dirty worker has no
/// selected-VM local-pid domain, so visible pid bits alone cannot prove a
/// retained pid belongs to this VM.
fn validate_dirty_local_pid_shape(user_fn: &ItemFn) -> syn::Result<()> {
    const DIAGNOSTIC: &str = "dirty Rustler LocalPid arguments and returns require DREAM's owned dirty VM local-pid-domain capability; use `schedule = \"Normal\"` for now";

    for input in &user_fn.sig.inputs {
        let FnArg::Typed(param) = input else {
            continue;
        };
        if is_rustler_env_type(&param.ty) {
            continue;
        }
        if type_contains_named_path(&param.ty, &["LocalPid"]) {
            return Err(syn::Error::new_spanned(&param.ty, DIAGNOSTIC));
        }
    }

    if matches!(&user_fn.sig.output, ReturnType::Type(_, ty) if type_contains_named_path(ty, &["LocalPid"]))
    {
        return Err(syn::Error::new_spanned(&user_fn.sig.output, DIAGNOSTIC));
    }
    Ok(())
}

/// Reject owned `ResourceArc` values on dirty call signatures. Resource terms
/// depend on the normal call's exact VM and loaded module-generation
/// capability, which a dirty worker cannot establish without weakening decode
/// identity or destructor ownership.
fn validate_dirty_resource_shape(user_fn: &ItemFn) -> syn::Result<()> {
    const DIAGNOSTIC: &str = "dirty Rustler ResourceArc arguments and returns require DREAM's owned dirty resource-call capability; use `schedule = \"Normal\"` for now";

    for input in &user_fn.sig.inputs {
        let FnArg::Typed(param) = input else {
            continue;
        };
        if is_rustler_env_type(&param.ty) {
            continue;
        }
        if type_contains_named_path(&param.ty, &["ResourceArc"]) {
            return Err(syn::Error::new_spanned(&param.ty, DIAGNOSTIC));
        }
    }

    if matches!(&user_fn.sig.output, ReturnType::Type(_, ty) if type_contains_named_path(ty, &["ResourceArc"]))
    {
        return Err(syn::Error::new_spanned(&user_fn.sig.output, DIAGNOSTIC));
    }
    Ok(())
}

/// Move every normal NIF onto one raw-term process Env pole.
///
/// DREAM's `#[bif]` sees only borrowed raw terms. Rustler owns rooting,
/// `Decoder` argument conversion, the unchanged user body, semantic
/// `NifReturnable` conversion, promotion, and the panic boundary under one
/// higher-ranked call lifetime. Because the macro never inspects the return
/// type's spelling, aliases behave exactly like their resolved Rust types.
fn lower_normal_semantic_call(
    user_fn: &mut ItemFn,
    env_param: Option<&(Pat, Type)>,
) -> syn::Result<()> {
    rebind_call_lifetimes(user_fn);
    let original_body = user_fn.block.clone();
    let original_output: Type = match &user_fn.sig.output {
        ReturnType::Default => parse_quote! { () },
        ReturnType::Type(_, ty) => (**ty).clone(),
    };
    let mut decode_bindings = Vec::new();
    let mut raw_index = 0_usize;

    for input in &mut user_fn.sig.inputs {
        let FnArg::Typed(param) = input else {
            continue;
        };
        if is_rustler_env_type(&param.ty) {
            continue;
        }
        let binding_pattern = (*param.pat).clone();
        let binding_type = (*param.ty).clone();
        let raw_ident = Ident::new(&format!("__rustler_raw_arg_{raw_index}"), param.span());
        raw_index += 1;
        decode_bindings.push(quote_spanned! {param.span()=>
            let #binding_pattern: #binding_type = match ::rustler::Decoder::decode(
                ::rustler::__private::root_term(
                    __rustler_call_env,
                    (*#raw_ident).clone(),
                ),
            ) {
                ::core::result::Result::Ok(__rustler_decoded) => __rustler_decoded,
                ::core::result::Result::Err(__rustler_error) => {
                    return ::rustler::__private::NifReturnable::into_returned(
                        __rustler_error,
                        __rustler_call_env,
                    );
                }
            };
        });
        *param.pat = parse_quote! { #raw_ident };
        *param.ty = parse_quote! { &::rustler::__private::term::Term };
    }

    let env_binding = env_param.map(|(pattern, _)| {
        quote! { let #pattern = __rustler_call_env; }
    });
    if env_param.is_some() {
        let first = user_fn
            .sig
            .inputs
            .first_mut()
            .expect("an Env parameter was found");
        *first = parse_quote! {
            __rustler_env_ops: &mut dyn ::rustler::__private::bif_traits::EnvOps
        };
    } else {
        user_fn.sig.inputs.insert(
            0,
            parse_quote! {
                __rustler_env_ops: &mut dyn ::rustler::__private::bif_traits::EnvOps
            },
        );
    }

    *user_fn.block = parse_quote!({
        ::rustler::__private::with_process_nif_call(
            __rustler_env_ops,
            move |__rustler_call_env| {
                #env_binding
                #(#decode_bindings)*
                let __rustler_returned: #original_output =
                    (move || -> #original_output #original_body)();
                ::rustler::__private::NifReturnable::into_returned(
                    __rustler_returned,
                    __rustler_call_env,
                )
            },
        )
    });
    user_fn.sig.output = parse_quote! {
        -> ::core::result::Result<
            ::rustler::__private::term::Term,
            ::rustler::__private::error::Exception,
        >
    };
    Ok(())
}

/// Move one dirty Rustler call through owned scheduler-to-worker transport,
/// then restore Rustler's ordinary codec semantics inside a worker-local arena.
///
/// The general `#[bif]` dirty adapter decodes each raw argv term to
/// `OwnedTerm` on the scheduler. This wrapper receives those detached values
/// on the worker, roots all of them in one fresh branded arena, runs Rustler's
/// `Decoder`, unchanged body, and `NifReturnable` fold, and returns the one
/// promoted raw term or exception. The outer dirty adapter immediately
/// detaches that completion for the scheduler handoff.
fn lower_dirty_semantic_call(
    user_fn: &mut ItemFn,
    env_param: Option<&(Pat, Type)>,
) -> syn::Result<()> {
    rebind_call_lifetimes(user_fn);
    let original_body = user_fn.block.clone();
    let original_output: Type = match &user_fn.sig.output {
        ReturnType::Default => parse_quote! { () },
        ReturnType::Type(_, ty) => (**ty).clone(),
    };
    let mut decode_bindings = Vec::new();
    let mut transport_inputs = Punctuated::new();
    let mut transport_names = Vec::new();
    let mut raw_index = 0_usize;

    for input in &user_fn.sig.inputs {
        let FnArg::Typed(param) = input else {
            continue;
        };
        if is_rustler_env_type(&param.ty) {
            continue;
        }
        let binding_pattern = (*param.pat).clone();
        let binding_type = (*param.ty).clone();
        let transport_ident = Ident::new(&format!("__rustler_owned_arg_{raw_index}"), param.span());
        let argument_index = syn::Index::from(raw_index);
        raw_index += 1;
        decode_bindings.push(quote_spanned! {param.span()=>
            let #binding_pattern: #binding_type = match ::rustler::Decoder::decode(
                __rustler_args[#argument_index],
            ) {
                ::core::result::Result::Ok(__rustler_decoded) => __rustler_decoded,
                ::core::result::Result::Err(__rustler_error) => {
                    return ::rustler::__private::NifReturnable::into_returned(
                        __rustler_error,
                        __rustler_call_env,
                    );
                }
            };
        });
        transport_inputs.push(parse_quote! {
            #transport_ident: ::rustler::__private::nif::OwnedTerm
        });
        transport_names.push(transport_ident);
    }

    let env_binding = env_param.map(|(pattern, _)| {
        quote! { let #pattern = __rustler_call_env; }
    });
    user_fn.sig.inputs = transport_inputs;
    *user_fn.block = parse_quote!({
        ::rustler::__private::with_dirty_nif_call(
            [#(#transport_names),*],
            move |__rustler_call_env, __rustler_args| {
                #env_binding
                #(#decode_bindings)*
                let __rustler_returned: #original_output =
                    (move || -> #original_output #original_body)();
                ::rustler::__private::NifReturnable::into_returned(
                    __rustler_returned,
                    __rustler_call_env,
                )
            },
        )
    });
    user_fn.sig.output = parse_quote! {
        -> ::core::result::Result<
            ::rustler::__private::term::Term,
            ::rustler::__private::error::Exception,
        >
    };
    Ok(())
}

/// Rebind source-declared call lifetimes to the higher-ranked Env lifetime.
///
/// Rustler authors commonly spell a term-preserving NIF as
/// `fn echo<'a>(term: Term<'a>) -> Term<'a>`. The generated DREAM BIF cannot
/// retain that outer generic: its live lifetime is introduced by the call
/// arena closure. Replacing only lifetimes declared by the NIF (never
/// `'static`) with `'_` lets Rust infer that one inner brand through aliases,
/// argument types, return types, and body annotations.
fn rebind_call_lifetimes(user_fn: &mut ItemFn) {
    let declared = user_fn
        .sig
        .generics
        .params
        .iter()
        .filter_map(|parameter| match parameter {
            syn::GenericParam::Lifetime(lifetime) => Some(lifetime.lifetime.ident.to_string()),
            _ => None,
        })
        .collect::<HashSet<_>>();
    if declared.is_empty() {
        return;
    }

    user_fn.sig.generics.params = user_fn
        .sig
        .generics
        .params
        .clone()
        .into_iter()
        .filter(|parameter| !matches!(parameter, syn::GenericParam::Lifetime(_)))
        .collect();
    CallLifetimeRebinder { declared }.visit_item_fn_mut(user_fn);
}

struct CallLifetimeRebinder {
    declared: HashSet<String>,
}

impl VisitMut for CallLifetimeRebinder {
    fn visit_lifetime_mut(&mut self, lifetime: &mut syn::Lifetime) {
        if self.declared.contains(&lifetime.ident.to_string()) {
            *lifetime = parse_quote!('_);
        } else {
            visit_mut::visit_lifetime_mut(self, lifetime);
        }
    }
}

/// Enforce Rustler 0.37's registration-name boundary.
///
/// Empty strings and printable ASCII punctuation are intentionally accepted:
/// upstream rejects only non-ASCII and ASCII control characters.
fn validate_nif_name(name: &str, span: Span) -> syn::Result<()> {
    if let Some(character) = name.chars().find(|character| !character.is_ascii()) {
        return Err(syn::Error::new(
            span,
            format!(
                "Rustler NIF name must contain only ASCII characters; found non-ASCII character {character:?}"
            ),
        ));
    }

    if let Some(control) = name.bytes().find(u8::is_ascii_control) {
        return Err(syn::Error::new(
            span,
            format!(
                "Rustler NIF name must not contain ASCII control characters; found U+{control:04X}"
            ),
        ));
    }

    Ok(())
}

enum RustlerSchedule {
    Normal,
    DirtyCpu(LitStr),
    DirtyIo(LitStr),
}

impl RustlerSchedule {
    fn is_dirty(&self) -> bool {
        !matches!(self, Self::Normal)
    }

    fn dream_schedule(&self) -> Option<LitStr> {
        match self {
            Self::Normal => None,
            Self::DirtyCpu(source) => Some(LitStr::new("dirty_cpu", source.span())),
            Self::DirtyIo(source) => Some(LitStr::new("dirty_io", source.span())),
        }
    }
}

/// Append the trailing `token: CancelToken` parameter DREAM's dirty `#[bif]`
/// body contract requires, ignored by the user's (unchanged) body.
///
/// A Rustler dirty NIF has no token parameter; `#[bif]` errors when a dirty
/// function's parameter count is not `arity + 1`. The leading underscore keeps
/// the ignored parameter warning-free, and the type is named through the shim's
/// `__private::resources` alias so it resolves in a crate that only depends on
/// `rustler`.
fn append_ignored_cancel_token(user_fn: &mut ItemFn) {
    user_fn.sig.inputs.push(parse_quote! {
        _rustler_cancel_token: ::rustler::__private::resources::cancel::CancelToken
    });
}

fn is_rustler_error_type(ty: &Type) -> bool {
    let Type::Path(path) = ty else {
        return false;
    };
    if path.qself.is_some() {
        return false;
    }
    let Some(last) = path.path.segments.last() else {
        return false;
    };
    if last.ident != "Error" {
        return false;
    }
    path.path.segments.len() == 1
        || path
            .path
            .segments
            .first()
            .is_some_and(|segment| segment.ident == "rustler")
}

/// The module string carried by `init!`.
struct InitArgs {
    module: LitStr,
    deprecated_function_list_warning: TokenStream2,
    load: Option<Expr>,
}

impl Parse for InitArgs {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let module_expr: Expr = input.parse().map_err(|_| {
            syn::Error::new(input.span(), "rustler::init! requires a module string")
        })?;
        let Expr::Lit(ExprLit {
            lit: Lit::Str(module),
            ..
        }) = module_expr
        else {
            return Err(syn::Error::new_spanned(
                module_expr,
                "rustler::init! module must be a string literal",
            ));
        };

        if input.is_empty() {
            return Ok(InitArgs {
                module,
                deprecated_function_list_warning: quote!(),
                load: None,
            });
        }

        input.parse::<Token![,]>().map_err(|_| {
            syn::Error::new(
                input.span(),
                "malformed rustler::init! arguments; expected a comma after the module string",
            )
        })?;

        // Rustler 0.37 accepts an array of NIF functions as its deprecated
        // second positional argument. It has ignored that list since 0.34;
        // DREAM likewise derives the function set from registered `#[nif]`
        // functions, but accepts the legacy shape for source compatibility.
        let deprecated_function_list_warning = if input.peek(syn::token::Bracket) {
            let functions: ExprArray = input.parse().map_err(|_| {
                syn::Error::new(
                    input.span(),
                    "malformed deprecated rustler::init! function list; expected `[function, ...]`",
                )
            })?;
            // Reproduce Rustler 0.37's warning shape and wording. The generated
            // deprecated item keeps ignored legacy syntax visible, while the
            // array span points the diagnostic at the argument to remove.
            let warning = quote_spanned!(functions.span() =>
                #[allow(dead_code)]
                fn rustler_init() {
                    #[deprecated(
                        since = "0.34.0",
                        note = "Passing NIF functions explicitly is deprecated and this argument is ignored, please remove it"
                    )]
                    #[allow(non_upper_case_globals)]
                    const explicit_nif_functions: () = ();
                    let _ = explicit_nif_functions;
                }
            );
            if input.is_empty() {
                return Ok(InitArgs {
                    module,
                    deprecated_function_list_warning: warning,
                    load: None,
                });
            }

            input.parse::<Token![,]>().map_err(|_| {
                syn::Error::new(
                    input.span(),
                    "malformed rustler::init! arguments; expected a comma before `load = callback`",
                )
            })?;
            warning
        } else {
            TokenStream2::new()
        };

        let mut load = None;
        loop {
            if input.is_empty() {
                break;
            }
            let option: Ident = input.parse().map_err(|_| unsupported_init_tail(input))?;
            input.parse::<Token![=]>().map_err(|_| {
                syn::Error::new(
                    option.span(),
                    "malformed rustler::init! option; expected `load = callback`",
                )
            })?;
            let value: Expr = input.parse().map_err(|_| {
                syn::Error::new(
                    input.span(),
                    "malformed rustler::init! load callback expression",
                )
            })?;
            if option == "load" {
                // Rustler selects the first `load` assignment.
                load.get_or_insert(value);
            } else {
                return Err(syn::Error::new(
                    option.span(),
                    format!(
                        "unsupported rustler::init! option `{option}`; DREAM accepts only `load = callback`"
                    ),
                ));
            }
            if input.is_empty() {
                break;
            }
            input.parse::<Token![,]>().map_err(|_| {
                syn::Error::new(
                    input.span(),
                    "malformed rustler::init! arguments; expected a comma between options",
                )
            })?;
        }

        Ok(InitArgs {
            module,
            deprecated_function_list_warning,
            load,
        })
    }
}

fn unsupported_init_tail(input: ParseStream) -> syn::Error {
    let fork = input.fork();
    if let Ok(option) = fork.parse::<Ident>()
        && fork.peek(Token![=])
    {
        let message = format!(
            "unsupported rustler::init! option `{option}`; DREAM accepts only `load = callback`"
        );
        return syn::Error::new(option.span(), message);
    }

    syn::Error::new(
        input.span(),
        "malformed rustler::init! arguments; expected an optional deprecated function list and `load = callback`",
    )
}

/// `rustler::init!("Elixir.Mod")`: bind the BEAM module once for the crate.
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
/// The deprecated function-list argument emits Rustler's deprecation warning
/// and is then ignored because DREAM derives the function set from the module's
/// linked BIFs. An optional Rustler `load = callback` is stored as a typed thunk
/// that the interpreter invokes outside the code-server lock after automatic
/// resource registration. Unknown options remain a compile error.
#[proc_macro]
pub fn init(input: TokenStream) -> TokenStream {
    let InitArgs {
        module,
        deprecated_function_list_warning,
        load,
    } = parse_macro_input!(input as InitArgs);
    let module_const = syn::Ident::new(MODULE_CONST, proc_macro2::Span::call_site());
    let (load_thunk, load_value) = match load {
        Some(load) => (
            quote! {
                #[doc(hidden)]
                fn __dream_rustler_load(
                    transaction: &mut ::rustler::__private::resources::NativeResourceTransaction,
                    timeslice: &mut dyn ::rustler::__private::resources::NativeLoadTimeslice,
                    references: &mut dyn ::rustler::__private::bif_traits::NifReferenceMint,
                    external_term: &mut dyn ::rustler::__private::bif_traits::NifExternalTermDecoder,
                    load_info: ::rustler::__private::term::Term,
                ) -> bool {
                    ::rustler::__private::run_init_callback(
                        transaction,
                        timeslice,
                        references,
                        external_term,
                        load_info,
                        |env, load_info| {
                            let callback = #load;
                            callback(env, load_info)
                        },
                    )
                }
            },
            quote!(Some(__dream_rustler_load)),
        ),
        None => (quote!(), quote!(None)),
    };
    quote! {
        #deprecated_function_list_warning

        /// The BEAM module this Rustler crate's NIFs are served under
        /// (generated by `rustler::init!`).
        #[doc(hidden)]
        pub const #module_const: &str = #module;

        #load_thunk

        // Register the module-keyed load_nif interception (commit 3). The
        // provenance/version are the consuming crate's own -- advisory only for
        // a module-keyed entry, since there is no external `.so` ABI to
        // range-check. Reached through the shim's `__private` re-exports so a
        // crate that depends only on `rustler` still registers it.
        ::rustler::__private::inventory::submit! {
            ::rustler::__private::code_server::nif_interception::ModuleNifInterception {
                module: #module,
                native_impl: env!("CARGO_PKG_NAME"),
                load: #load_value,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nif_names_accept_rustlers_complete_non_control_ascii_profile() {
        for name in ["", "plain_name", "name with spaces", "!~"] {
            assert!(
                validate_nif_name(name, Span::call_site()).is_ok(),
                "expected Rustler to accept {name:?}"
            );
        }
    }

    #[test]
    fn nif_names_reject_the_first_non_ascii_character() {
        let error = validate_nif_name("ascii_then_é雪", Span::call_site()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Rustler NIF name must contain only ASCII characters; found non-ASCII character 'é'"
        );
    }

    #[test]
    fn nif_names_reject_the_first_ascii_control_character() {
        let error = validate_nif_name("ascii\nthen\u{7f}", Span::call_site()).unwrap_err();
        assert_eq!(
            error.to_string(),
            "Rustler NIF name must not contain ASCII control characters; found U+000A"
        );
    }

    #[test]
    fn normal_nif_expansion_is_semantic_and_alias_agnostic() {
        let source: ItemFn = parse_quote! {
            fn echo<'call>(term: rustler::Term<'call>) -> AppResult<'call> {
                Ok(term)
            }
        };
        let expanded = lower_nif(TokenStream2::new(), source)
            .expect("normal semantic lowering")
            .to_string();

        assert!(expanded.contains("with_process_nif_call"));
        assert!(expanded.contains("Decoder :: decode"));
        assert!(expanded.contains("NifReturnable :: into_returned"));
        assert!(expanded.contains("AppResult < '_ >"));
        assert!(!expanded.contains("fn echo < 'call >"));
    }
}
