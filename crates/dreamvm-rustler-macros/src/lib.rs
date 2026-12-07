//! Write Rustler NIFs that compile and run on both stock BEAM and DREAM from
//! one source.
//!
//! `#[nif]` wraps a Rustler NIF in a DREAM native function and registers it,
//! `init!` binds the BEAM module once at the crate root, and Rustler's product
//! and enum derives generate ordinary `Encoder` and `Decoder` implementations.
//! Each macro emits ordinary DREAM constructs under Rustler's names, so a
//! Rustler 0.37 crate that stays within the shim's supported surface compiles
//! without source changes once its Cargo dependency points at the DREAM shim.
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
//! to a native-function wrapper with link-time registrations, plus codec
//! implementations. One Rustler source file then builds and runs unchanged on
//! stock BEAM, where real Rustler loads a compiled `.so`, and on DREAM, where
//! the wrapped NIFs are linked into the build.
//!
//! The pairing rests on a Rustler crate being one BEAM module per crate.
//! `init!("Mod")` defines a crate-root `const __DREAM_RUSTLER_MODULE`, and each
//! `#[nif]` registration reads its module from that const.
//!
//! # Main entry points
//!
//! - [`nif`]: wrap and register a `#[rustler::nif]` function.
//! - [`resource_impl`]: declare a Rustler resource type and its callbacks.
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
//! reaches the runtime only through `::rustler::...` paths, alongside plain
//! `::core` and `::std` items. It carries no runtime and defines no feature
//! flags. The generated registrations and codec impls are ordinary DREAM
//! constructs; the macro layer is a source-compatible preprocessor over
//! Rustler's attribute and derive names.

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
use proc_macro2::{Group, Span, TokenStream as TokenStream2, TokenTree};
use quote::{format_ident, quote, quote_spanned};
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

/// `#[rustler::nif]`: wrap a Rustler NIF as a registered DREAM native function.
///
/// Every NIF body, normal or dirty, keeps its source-level Rustler signature
/// inside one generated wrapper that decodes the arguments and encodes the
/// result at a call-scoped codec boundary. The `schedule` option selects the
/// scheduler class the wrapper runs the body on. The registration takes its
/// module from the crate-root const `init!` defines, its name from the
/// function or the `name` option, and its arity from the non-`Env`
/// parameters; every NIF has the same fixed base cost. Supported options
/// mirror the Rustler common profile:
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

/// `#[rustler::resource_impl]`: declare a resource type and its callbacks.
///
/// Implemented `destructor` and `down` callbacks are recorded in the
/// registration, as in Rustler. By default the type registers automatically
/// when its module loads; `register = false` leaves registration to
/// `Env::register` in the load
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

    // Like Rustler, each source callback `fn foo` sets `IMPLEMENTS_FOO` once
    // (cfg-split definitions share it) unless the impl spells that constant.
    let existing: HashSet<String> = implementation
        .items
        .iter()
        .filter_map(|item| match item {
            ImplItem::Fn(function) => Some(function.sig.ident.to_string()),
            ImplItem::Const(constant) => Some(constant.ident.to_string()),
            _ => None,
        })
        .collect();
    let mut callback_flags: Vec<String> = Vec::new();
    for item in &implementation.items {
        if let ImplItem::Fn(function) = item {
            let flag = format!(
                "IMPLEMENTS_{}",
                function.sig.ident.to_string().to_uppercase()
            );
            if !existing.contains(&flag) && !callback_flags.contains(&flag) {
                callback_flags.push(flag);
            }
        }
    }
    for flag in callback_flags {
        let flag = Ident::new(&flag, Span::call_site());
        implementation
            .items
            .push(parse_quote!(const #flag: bool = true;));
    }

    let last_ident_str = type_path
        .path
        .segments
        .last()
        .map_or_else(|| "Unknown".to_owned(), |seg| seg.ident.to_string());
    let custom_name_str = name
        .as_ref()
        .map_or_else(|| last_ident_str.clone(), LitStr::value);
    let env_key = format!("DREAMVM_LAYOUT_{last_ident_str}");
    if !existing.contains("TYPE_NAME") {
        implementation
            .items
            .push(parse_quote!(const TYPE_NAME: &'static str = #custom_name_str;));
    }
    if !existing.contains("LAYOUT_HASH") {
        implementation.items.push(parse_quote!(
            const LAYOUT_HASH: u64 = ::rustler::__private::resources::LayoutHasher::new(
                ::core::concat!(::core::module_path!(), "::", #custom_name_str),
            )
            .u64(::core::mem::size_of::<#type_path>() as u64)
            .u64(::core::mem::align_of::<#type_path>() as u64)
            .opt_str(::core::option_env!(#env_key))
            .finish();
        ));
    }
    if !existing.contains("dev_reborrow_verified") {
        // The dev-reload cfg sits inside the generated body, so its lint
        // allowance covers only this method and never the user's items.
        implementation.items.push(parse_quote!(
            #[allow(unexpected_cfgs)]
            fn dev_reborrow_verified<'__a>(
                __any: &'__a (dyn ::core::any::Any + ::core::marker::Send + ::core::marker::Sync),
                __stored: &::rustler::__private::resources::ResourceLayoutMeta,
            ) -> ::core::option::Option<&'__a Self> {
                #[cfg(dreamvm_dev_reload)]
                let __verified = {
                    let __exp = ::rustler::__private::resources::ResourceLayoutMeta::with_shape(
                        <Self as ::rustler::Resource>::TYPE_NAME,
                        <Self as ::rustler::Resource>::LAYOUT_HASH,
                        __stored.dylib_gen.max(1),
                        ::core::mem::size_of::<Self>(),
                        ::core::mem::align_of::<Self>(),
                    );
                    ::rustler::__private::dev_reload::borrow_verified_dev_resource::<Self>(
                        __any, __stored, &__exp,
                    )
                };
                #[cfg(not(dreamvm_dev_reload))]
                let __verified = {
                    let _ = __stored;
                    __any.downcast_ref::<Self>()
                };
                __verified
            }
        ));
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
            ::rustler::__private::inventory::submit! {
                ::rustler::__private::CoreRustlerResourceInit {
                    module: crate::#module_const,
                    native_impl: env!("CARGO_PKG_NAME"),
                    registration: #registration,
                    register_fn: ::rustler::__private::stage_resource_in_tx::<#type_path>,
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

/// Stands in for caller-written `rustler` path segments while a Core derive
/// generates its code, so rebasing cannot touch caller paths.
const CALLER_RUSTLER_SENTINEL: &str = "__dreamvm_caller_rustler";

/// Renames every `rustler` path segment of the caller's declaration to
/// [`CALLER_RUSTLER_SENTINEL`]. Helper attributes such as `#[rustler(...)]`
/// are read by the generators and stay as written.
struct ShieldCallerRustler;

impl VisitMut for ShieldCallerRustler {
    fn visit_attribute_mut(&mut self, _attribute: &mut syn::Attribute) {}

    fn visit_path_segment_mut(&mut self, segment: &mut syn::PathSegment) {
        if segment.ident == "rustler" {
            segment.ident = Ident::new(CALLER_RUSTLER_SENTINEL, segment.ident.span());
        }
        visit_mut::visit_path_segment_mut(self, segment);
    }
}

/// Expands a Core derive: the generator's `::rustler::` references are rebased
/// onto `::rustler::core_rustler::`, while every path the caller wrote keeps
/// its original segments.
fn core_derive(
    input: TokenStream,
    generate: impl FnOnce(&syn::DeriveInput) -> syn::Result<TokenStream2>,
) -> TokenStream {
    let ast = parse_macro_input!(input as syn::DeriveInput);
    expand_core_derive(ast, generate)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn expand_core_derive(
    mut ast: syn::DeriveInput,
    generate: impl FnOnce(&syn::DeriveInput) -> syn::Result<TokenStream2>,
) -> syn::Result<TokenStream2> {
    ShieldCallerRustler.visit_derive_input_mut(&mut ast);
    generate(&ast).map(rewrite_rustler_root_to_core_rustler)
}

/// Rebases generator-owned `::rustler` roots onto `::rustler::core_rustler` and
/// restores the caller segments shielded by [`ShieldCallerRustler`].
fn rewrite_rustler_root_to_core_rustler(stream: TokenStream2) -> TokenStream2 {
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    let mut out = TokenStream2::new();
    let mut i = 0;
    while i < tokens.len() {
        let is_double_colon = matches!(tokens.get(i), Some(TokenTree::Punct(p)) if p.as_char() == ':')
            && matches!(tokens.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == ':');
        if is_double_colon
            && let Some(TokenTree::Ident(root)) = tokens.get(i + 2)
            && root == "rustler"
        {
            let span = root.span();
            let rustler_id = Ident::new("rustler", span);
            let core_id = Ident::new("core_rustler", span);
            out.extend(quote! { ::#rustler_id::#core_id });
            i += 3;
            continue;
        }
        match &tokens[i] {
            TokenTree::Group(group) => {
                let mut replaced = Group::new(
                    group.delimiter(),
                    rewrite_rustler_root_to_core_rustler(group.stream()),
                );
                replaced.set_span(group.span());
                out.extend([TokenTree::Group(replaced)]);
            }
            TokenTree::Ident(ident) if ident == CALLER_RUSTLER_SENTINEL => {
                out.extend([TokenTree::Ident(Ident::new("rustler", ident.span()))]);
            }
            token => out.extend([token.clone()]),
        }
        i += 1;
    }
    out
}

/// Derive `core_rustler`'s atom-keyed map codec for a named or unit struct.
#[doc(hidden)]
#[proc_macro_derive(CoreNifMap, attributes(rustler))]
pub fn core_nif_map(input: TokenStream) -> TokenStream {
    core_derive(input, map::transcoder_decorator)
}

/// Derive `core_rustler`'s fixed-arity tuple codec for a struct.
#[doc(hidden)]
#[proc_macro_derive(CoreNifTuple, attributes(rustler))]
pub fn core_nif_tuple(input: TokenStream) -> TokenStream {
    core_derive(input, tuple::transcoder_decorator)
}

/// Derive `core_rustler`'s tagged record codec for a struct.
#[doc(hidden)]
#[proc_macro_derive(CoreNifRecord, attributes(tag, rustler))]
pub fn core_nif_record(input: TokenStream) -> TokenStream {
    core_derive(input, record::transcoder_decorator)
}

/// Derive `core_rustler`'s Elixir struct codec for a named or unit struct.
#[doc(hidden)]
#[proc_macro_derive(CoreNifStruct, attributes(module, rustler))]
pub fn core_nif_struct(input: TokenStream) -> TokenStream {
    core_derive(input, |ast| ex_struct::transcoder_decorator(ast, false))
}

/// Derive `core_rustler`'s Elixir exception-struct codec for a named or unit struct.
#[doc(hidden)]
#[proc_macro_derive(CoreNifException, attributes(module, rustler))]
pub fn core_nif_exception(input: TokenStream) -> TokenStream {
    core_derive(input, |ast| ex_struct::transcoder_decorator(ast, true))
}

/// Derive `core_rustler`'s atom-union codec for an enum containing only unit variants.
#[doc(hidden)]
#[proc_macro_derive(CoreNifUnitEnum, attributes(rustler))]
pub fn core_nif_unit_enum(input: TokenStream) -> TokenStream {
    core_derive(input, unit_enum::transcoder_decorator)
}

/// Derive `core_rustler`'s atom/tuple codec for a mixed-shape enum.
#[doc(hidden)]
#[proc_macro_derive(CoreNifTaggedEnum, attributes(rustler))]
pub fn core_nif_tagged_enum(input: TokenStream) -> TokenStream {
    core_derive(input, tagged_enum::transcoder_decorator)
}

/// Derive `core_rustler`'s first-matching codec for a newtype-only enum.
#[doc(hidden)]
#[proc_macro_derive(CoreNifUntaggedEnum, attributes(rustler))]
pub fn core_nif_untagged_enum(input: TokenStream) -> TokenStream {
    core_derive(input, untagged_enum::transcoder_decorator)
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
                        "DirtyCpu" => RustlerSchedule::DirtyCpu,
                        "DirtyIo" => RustlerSchedule::DirtyIo,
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
    lower_core_nif_call(&mut user_fn, env_param.as_ref(), &schedule, &exported_name)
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

fn lower_core_nif_call(
    user_fn: &mut ItemFn,
    env_param: Option<&(Pat, Type)>,
    schedule: &RustlerSchedule,
    exported_name: &str,
) -> syn::Result<TokenStream2> {
    // An opaque return type is valid only on a function, so the original
    // declaration is kept whole and called, as Rustler itself keeps it.
    let opaque_return = matches!(
        &user_fn.sig.output,
        ReturnType::Type(_, ty) if contains_impl_trait(ty)
    );
    let original_fn = opaque_return.then(|| user_fn.clone());
    rebind_call_lifetimes(user_fn);
    let original_body = &user_fn.block;
    let output: Type = match &user_fn.sig.output {
        ReturnType::Default => parse_quote! { () },
        ReturnType::Type(_, ty) => (**ty).clone(),
    };
    let mut decode = Vec::new();
    let mut call_args = Vec::new();
    let mut arity = 0_usize;
    for input in &user_fn.sig.inputs {
        let FnArg::Typed(param) = input else {
            return Err(syn::Error::new_spanned(
                input,
                "Rustler NIFs cannot receive self",
            ));
        };
        if is_rustler_env_type(&param.ty) {
            call_args.push(quote! { __rustler_env });
            continue;
        }
        let ty = &param.ty;
        let index = syn::Index::from(arity);
        // The original declaration receives each decoded value as a whole, so
        // its own parameter pattern binds it.
        let pattern = if opaque_return {
            let argument = format_ident!("__rustler_arg_{arity}");
            call_args.push(quote! { #argument });
            quote! { #argument }
        } else {
            let pattern = &param.pat;
            quote! { #pattern }
        };
        arity += 1;
        decode.push(quote_spanned! {param.span()=>
            let #pattern: #ty = match ::rustler::Decoder::decode(__rustler_args[#index]) {
                ::core::result::Result::Ok(value) => value,
                ::core::result::Result::Err(error) => return ::core::result::Result::Err(error),
            };
        });
    }
    let env = env_param
        .filter(|_| !opaque_return)
        .map(|(pattern, _)| quote! { let #pattern = __rustler_env; });
    let invoke = match original_fn {
        Some(mut original) => {
            original.attrs.clear();
            original.vis = syn::Visibility::Inherited;
            original.sig.ident = Ident::new("__rustler_nif_body", user_fn.sig.ident.span());
            quote! {
                #original
                let value = __rustler_nif_body(#(#call_args),*);
            }
        }
        None => quote! {
            let value: #output = (move || -> #output #original_body)();
        },
    };
    let name = &user_fn.sig.ident;
    let upper = name.to_string().to_uppercase();
    let item_module_const = Ident::new(&format!("{upper}_MODULE"), name.span());
    let item_name_const = Ident::new(&format!("{upper}_NAME"), name.span());
    let item_arity_const = Ident::new(&format!("{upper}_ARITY"), name.span());
    let item_bif_const = Ident::new(&format!("{upper}_BIF"), name.span());
    let module_const = Ident::new(MODULE_CONST, Span::call_site());
    let attrs = &user_fn.attrs;
    let callback_attrs: Vec<_> = attrs
        .iter()
        .filter(|attribute| {
            attribute.path().is_ident("cfg") || attribute.path().is_ident("cfg_attr")
        })
        .collect();
    let visibility = &user_fn.vis;
    let (scheduler, schedule_str) = match schedule {
        RustlerSchedule::Normal => (quote! { Normal }, "normal"),
        RustlerSchedule::DirtyCpu => (quote! { DirtyCpu }, "dirty_cpu"),
        RustlerSchedule::DirtyIo => (quote! { DirtyIo }, "dirty_io"),
    };
    let arity_u32 = arity as u32;
    Ok(quote! {
        #(#callback_attrs)*
        #[doc(hidden)]
        #[allow(dead_code, non_upper_case_globals)]
        pub const #item_module_const: &str = crate::#module_const;
        #(#callback_attrs)*
        #[doc(hidden)]
        #[allow(dead_code, non_upper_case_globals)]
        pub const #item_name_const: &str = #exported_name;
        #(#callback_attrs)*
        #[doc(hidden)]
        #[allow(dead_code, non_upper_case_globals)]
        pub const #item_arity_const: u32 = #arity_u32;
        #(#callback_attrs)*
        #[doc(hidden)]
        #[allow(dead_code, non_upper_case_globals)]
        pub const #item_bif_const: ::rustler::__private::core_bif::BifDeclaration =
            ::rustler::__private::core_bif::BifDeclaration {
                module: crate::#module_const,
                function: #exported_name,
                arity: #arity_u32,
                native_impl: env!("CARGO_PKG_NAME"),
            };
        #(#callback_attrs)*
        ::rustler::__private::inventory::submit! {
            ::rustler::__private::core_bif::BifDeclaration {
                module: crate::#module_const,
                function: #exported_name,
                arity: #arity_u32,
                native_impl: env!("CARGO_PKG_NAME"),
            }
        }
        #(#callback_attrs)*
        ::rustler::__private::inventory::submit! {
            ::rustler::__private::resources::NativeNifScheduleDeclaration {
                module: crate::#module_const,
                function: #exported_name,
                arity: #arity_u32,
                native_impl: env!("CARGO_PKG_NAME"),
                schedule: #schedule_str,
            }
        }
        #(#callback_attrs)*
        ::rustler::__private::inventory::submit! {
            ::rustler::__private::core_bif::CoreBifRegistration {
                module: crate::#module_const,
                function: #exported_name,
                arity: #arity_u32,
                base_cost: 1,
                capability: ::core::option::Option::None,
                // A NIF replaces its module's stub only in the module instance
                // whose `load_nif` committed, so it is reachable only through
                // that stub, never by external MFA lookup.
                is_public: false,
                wants_process: true,
                func: #name,
                reentrant: ::core::option::Option::None,
                native_impl: env!("CARGO_PKG_NAME"),
                origin: ::core::module_path!(),
            }
        }
        #(#attrs)*
        #visibility fn #name<'__ctx, '__call, '__vm>(
            __core_env: &mut ::rustler::__private::core_bif::CoreBifEnv<'__ctx, '__call, '__vm>,
            __core_args: &[::rustler::__private::core_bif::BifVal<'__call>],
        ) -> ::rustler::__private::core_bif::BifRet<'__call> {
            ::rustler::__private::invoke_core_nif_on_env(
                __core_env,
                __core_args,
                ::rustler::SchedulerFlags::#scheduler,
                crate::#module_const,
                env!("CARGO_PKG_NAME"),
                |__rustler_env, __rustler_args| {
                    #env
                    #(#decode)*
                    #invoke
                    ::rustler::__private::NifReturnable::into_returned(value, __rustler_env)
                },
            )
        }
    })
}

/// Whether `ty` contains an `impl Trait`, which only a function return can state.
fn contains_impl_trait(ty: &Type) -> bool {
    struct Finder(bool);
    impl VisitMut for Finder {
        fn visit_type_impl_trait_mut(&mut self, _: &mut syn::TypeImplTrait) {
            self.0 = true;
        }
    }
    let mut finder = Finder(false);
    finder.visit_type_mut(&mut ty.clone());
    finder.0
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
    let mut rebinder = CallLifetimeRebinder { declared };
    rebinder.visit_signature_mut(&mut user_fn.sig);
    rebinder.visit_block_mut(&mut user_fn.block);
}

struct CallLifetimeRebinder {
    declared: HashSet<String>,
}

impl VisitMut for CallLifetimeRebinder {
    // Nested items cannot capture the enclosing function's generic lifetimes,
    // so any same-spelled lifetime inside a nested fn/struct/impl/etc. belongs
    // to that inner item's own scope.
    fn visit_item_mut(&mut self, _item: &mut syn::Item) {}

    // Loop/block labels use `syn::Lifetime` syntax but are not lifetime binders.
    fn visit_label_mut(&mut self, _label: &mut syn::Label) {}

    fn visit_expr_break_mut(&mut self, expr: &mut syn::ExprBreak) {
        for attr in &mut expr.attrs {
            self.visit_attribute_mut(attr);
        }
        if let Some(value) = &mut expr.expr {
            self.visit_expr_mut(value);
        }
    }

    fn visit_expr_continue_mut(&mut self, expr: &mut syn::ExprContinue) {
        for attr in &mut expr.attrs {
            self.visit_attribute_mut(attr);
        }
    }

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
    DirtyCpu,
    DirtyIo,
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
            let option: Ident = input.parse().map_err(|_| {
                syn::Error::new(
                    input.span(),
                    "malformed rustler::init! arguments; expected an optional deprecated function list and `load = callback`",
                )
            })?;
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

/// `rustler::init!("Elixir.Mod")`: bind the BEAM module once for the crate.
///
/// Emits:
///
/// - a crate-root `const __DREAM_RUSTLER_MODULE` that every `#[nif]` in the
///   crate reads (a Rustler crate is one module per crate, so a single const is
///   exactly right);
/// - a module-init registration carrying the optional load callback, which
///   the module's `load_nif` activation runs;
/// - a module-init declaration recording whether a load callback exists;
/// - a module-keyed `ModuleNifInterception` registration so the wrapper's
///   `-on_load`/`load_nif` commits on DREAM. Stock BEAM would load the `.so`;
///   DREAM has no `.so` to key on (the NIFs are linked into the build), so the
///   interception is keyed on the module the `init!` names; and
/// - a reference that keeps the shim's runtime adapter linked, plus a marker
///   read only by development reload builds.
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
    let (load_thunk, core_load_opt, has_load_callback) = match load {
        Some(load) => (
            quote! {
                #[doc(hidden)]
                fn __dream_rustler_core_load<'__call>(
                    __env: ::rustler::Env<'__call>,
                    __load_info: ::rustler::Term<'__call>,
                ) -> bool {
                    let __callback = #load;
                    ::std::panic::catch_unwind(::std::panic::AssertUnwindSafe(move || {
                        __callback(__env, __load_info)
                    }))
                    .unwrap_or(false)
                }
            },
            quote! { ::core::option::Option::Some(__dream_rustler_core_load) },
            true,
        ),
        None => (quote!(), quote! { ::core::option::Option::None }, false),
    };
    quote! {
        #deprecated_function_list_warning

        /// The BEAM module this Rustler crate's NIFs are served under
        /// (generated by `rustler::init!`).
        #[doc(hidden)]
        pub const #module_const: &str = #module;

        const _: fn() = ::rustler::__private::retain_rustler_runtime_adapter;

        #load_thunk

        ::rustler::__private::inventory::submit! {
            ::rustler::__private::CoreRustlerModuleInit {
                module: #module,
                native_impl: env!("CARGO_PKG_NAME"),
                load: #core_load_opt,
            }
        }

        ::rustler::__private::inventory::submit! {
            ::rustler::__private::resources::NativeModuleInitDeclaration {
                module: #module,
                native_impl: env!("CARGO_PKG_NAME"),
                load_callback: #has_load_callback,
            }
        }

        ::rustler::__private::inventory::submit! {
            ::rustler::__private::core_code::ModuleNifInterception {
                module: #module,
                native_impl: env!("CARGO_PKG_NAME"),
                verified_against:
                    ::rustler::__private::core_code::VerifiedAgainst {
                        provenance: concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION")),
                        version: env!("CARGO_PKG_VERSION"),
                    },
            }
        }

        #[allow(unexpected_cfgs)]
        const _: () = {
            #[cfg(dreamvm_dev_reload)]
            const __DREAMVM_DEV_RUSTLER_INIT_MODULE: &str = #module;
        };
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lowered(function: ItemFn) -> String {
        let mut function = function;
        let env = rustler_env_param(&function).expect("env placement");
        lower_core_nif_call(
            &mut function,
            env.as_ref(),
            &RustlerSchedule::Normal,
            "probe",
        )
        .expect("lowers")
        .to_string()
    }

    /// A return-position `impl Trait` is valid only on a function, so the
    /// lowering calls the declaration instead of copying its return type into
    /// closure and local annotations.
    #[test]
    fn opaque_return_types_stay_on_the_declared_function() {
        let out = lowered(parse_quote! {
            fn probe<'a>(env: Env<'a>, left: i64) -> impl ::rustler::Encoder + 'a { left }
        });

        assert!(
            out.contains("fn __rustler_nif_body < 'a > (env : Env < 'a > , left : i64) -> impl"),
            "the declaration keeps its signature: {out}"
        );
        assert!(
            out.contains("let value = __rustler_nif_body (__rustler_env , __rustler_arg_0) ;"),
            "the value is inferred at the call: {out}"
        );
        assert!(!out.contains("let value : impl"), "no opaque local: {out}");
        assert!(!out.contains("move ||"), "no opaque closure: {out}");
    }

    #[test]
    fn concrete_return_types_keep_the_annotated_closure() {
        let out = lowered(parse_quote! {
            fn probe(left: i64) -> i64 { left }
        });

        assert!(out.contains("let value : i64 = (move || -> i64"), "{out}");
        assert!(!out.contains("__rustler_nif_body"), "{out}");
    }

    /// Core derives rebase only what they generate: a caller path with a
    /// `rustler` segment, leading or interior, expands exactly as written.
    #[test]
    fn core_derive_rebases_generated_paths_and_keeps_caller_paths() {
        let ast: syn::DeriveInput = parse_quote! {
            enum Shape {
                Inner(shapes::rustler::Inner),
                Root(::rustler::Term<'static>),
            }
        };
        let out = expand_core_derive(ast, untagged_enum::transcoder_decorator)
            .expect("expands")
            .to_string();

        assert!(
            out.contains("shapes :: rustler :: Inner"),
            "interior segment must stay: {out}"
        );
        assert!(
            !out.contains("shapes :: rustler :: core_rustler"),
            "interior segment must not be rebased: {out}"
        );
        assert!(
            out.contains("< :: rustler :: Term < 'static >"),
            "caller's absolute path must stay: {out}"
        );
        assert!(
            !out.contains("core_rustler :: Term < 'static >"),
            "caller's absolute path must not be rebased: {out}"
        );
        assert!(
            out.contains(":: rustler :: core_rustler ::"),
            "generated references must be rebased: {out}"
        );
        assert!(
            !out.contains(CALLER_RUSTLER_SENTINEL),
            "the shield must not leak into the expansion: {out}"
        );
    }

    #[test]
    fn nif_names_accept_empty_spaced_and_punctuated_ascii_samples() {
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

        assert!(expanded.contains("invoke_core_nif_on_env"));
        assert!(expanded.contains("Decoder :: decode"));
        assert!(expanded.contains("NifReturnable :: into_returned"));
        assert!(expanded.contains("AppResult < '_ >"));
    }
}
