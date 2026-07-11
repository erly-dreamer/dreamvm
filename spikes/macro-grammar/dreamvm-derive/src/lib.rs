//! Spike-grade proc macros for DREAM's v0.8 interop derive/attribute layer.
//!
//! Correctness-of-shape, not performance. Generated code targets a fixed
//! runtime crate spelled `::consumer` here (the spike's stand-in for the real
//! `dreamvm-interop` prelude), so the derives are exercised from external test
//! crates that `use consumer::...`.

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as TokenStream2};
use quote::{format_ident, quote};
use syn::{
    parse_macro_input, punctuated::Punctuated, Data, DeriveInput, Fields, ForeignItemFn,
    GenericParam, Ident, Lifetime, LifetimeParam, LitStr, ReturnType, Token, Type, Visibility,
};

/// Path to the runtime prelude crate. Real DREAM would spell this
/// `::dreamvm_interop`; the spike uses `::consumer`.
fn rt() -> TokenStream2 {
    quote!(::consumer)
}

// ===========================================================================
// #[term(...)] container config
// ===========================================================================

#[derive(Default)]
struct TermCfg {
    tuple: bool,
    tag: Option<String>,
    untagged: bool,
}

fn parse_term_cfg(attrs: &[syn::Attribute]) -> syn::Result<TermCfg> {
    let mut cfg = TermCfg::default();
    for attr in attrs.iter().filter(|a| a.path().is_ident("term")) {
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("tuple") {
                cfg.tuple = true;
                Ok(())
            } else if meta.path.is_ident("untagged") {
                cfg.untagged = true;
                Ok(())
            } else if meta.path.is_ident("tag") {
                let s: LitStr = meta.value()?.parse()?;
                cfg.tag = Some(s.value());
                Ok(())
            } else {
                Err(meta.error(
                    "unknown `#[term(...)]` option; expected one of: `tuple`, \
                     `tag = \"...\"`, `untagged`",
                ))
            }
        })?;
    }
    Ok(cfg)
}

fn to_snake(s: &str) -> String {
    let mut out = String::new();
    for (i, ch) in s.char_indices() {
        if ch.is_uppercase() {
            if i != 0 {
                out.push('_');
            }
            out.extend(ch.to_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}

/// True if a type is spelled `Option<..>` at the surface. Used so map decode
/// treats an ABSENT field as `None` (map-shaped protocols tolerate field
/// addition), distinct from a present `nil`.
fn option_inner(ty: &Type) -> Option<&Type> {
    let Type::Path(tp) = ty else { return None };
    let seg = tp.path.segments.last()?;
    if seg.ident != "Option" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &seg.arguments else {
        return None;
    };
    args.args.iter().find_map(|a| match a {
        syn::GenericArgument::Type(t) => Some(t),
        _ => None,
    })
}

/// Add `T: <trait>` to each type param. `trait_toks` is e.g. `::consumer::Encode`.
fn bound_type_params(generics: &mut syn::Generics, trait_toks: &TokenStream2) {
    let idents: Vec<Ident> = generics.type_params().map(|tp| tp.ident.clone()).collect();
    if idents.is_empty() {
        return;
    }
    let where_clause = generics.make_where_clause();
    for id in idents {
        where_clause
            .predicates
            .push(syn::parse_quote!(#id: #trait_toks));
    }
}

// ===========================================================================
// #[derive(Encode)]
// ===========================================================================

#[proc_macro_derive(Encode, attributes(term))]
pub fn derive_encode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_encode(input)
        .unwrap_or_else(|e| e.to_compile_error())
        .into()
}

fn expand_encode(input: DeriveInput) -> syn::Result<TokenStream2> {
    let cfg = parse_term_cfg(&input.attrs)?;
    let rt = rt();
    let name = &input.ident;

    if cfg.untagged {
        return Err(syn::Error::new_spanned(
            name,
            "`#[term(untagged)]` is DECODE-ONLY: untagged encoding is ambiguous \
             by construction (two variants can share a wire shape, so there is no \
             way to pick one on the way out). Remove `Encode` from the derive \
             list, or drop `#[term(untagged)]` and use a tagged enum if you need \
             to encode.",
        ));
    }

    let mut generics = input.generics.clone();
    bound_type_params(&mut generics, &quote!(#rt::Encode));
    let (impl_g, ty_g, where_c) = generics.split_for_impl();

    let body = match &input.data {
        Data::Struct(s) => encode_struct_body(&cfg, name, &s.fields, &rt),
        Data::Enum(e) => encode_enum_body(name, &e.variants, &rt),
        Data::Union(_) => {
            return Err(syn::Error::new_spanned(
                name,
                "`Encode` cannot be derived for unions",
            ))
        }
    };

    Ok(quote! {
        impl #impl_g #rt::Encode for #name #ty_g #where_c {
            fn encode(&self, b: &mut #rt::TermBuilder) {
                #body
            }
        }
    })
}

fn encode_struct_body(
    cfg: &TermCfg,
    name: &Ident,
    fields: &Fields,
    rt: &TokenStream2,
) -> TokenStream2 {
    let named = matches!(fields, Fields::Named(_));
    // named + no explicit tuple => map (default); otherwise tagged tuple.
    if named && !cfg.tuple {
        let entries = fields.iter().map(|f| {
            let id = f.ident.as_ref().unwrap();
            let key = id.to_string();
            quote!( (#key.to_string(), #rt::TermBuilder::encode_to_val(&self.#id)) )
        });
        quote!( b.map(::std::vec![ #(#entries),* ]); )
    } else {
        let tag = cfg
            .tag
            .clone()
            .unwrap_or_else(|| to_snake(&name.to_string()));
        let vals = fields.iter().enumerate().map(|(i, f)| match &f.ident {
            Some(id) => quote!( #rt::TermBuilder::encode_to_val(&self.#id) ),
            None => {
                let idx = syn::Index::from(i);
                quote!( #rt::TermBuilder::encode_to_val(&self.#idx) )
            }
        });
        quote!( b.tuple(::std::vec![ #rt::Val::Atom(#tag.to_string()), #(#vals),* ]); )
    }
}

fn encode_enum_body(
    name: &Ident,
    variants: &Punctuated<syn::Variant, Token![,]>,
    rt: &TokenStream2,
) -> TokenStream2 {
    let arms = variants.iter().map(|v| {
        let vid = &v.ident;
        let tag = to_snake(&vid.to_string());
        match &v.fields {
            Fields::Unit => quote!( #name::#vid => b.atom(#tag), ),
            Fields::Unnamed(u) => {
                let binds: Vec<Ident> = (0..u.unnamed.len())
                    .map(|i| format_ident!("__f{i}"))
                    .collect();
                let vals = binds
                    .iter()
                    .map(|bnd| quote!( #rt::TermBuilder::encode_to_val(#bnd) ));
                quote!( #name::#vid( #(#binds),* ) =>
                    b.tuple(::std::vec![ #rt::Val::Atom(#tag.to_string()), #(#vals),* ]), )
            }
            Fields::Named(n) => {
                let binds: Vec<&Ident> =
                    n.named.iter().map(|f| f.ident.as_ref().unwrap()).collect();
                let vals = binds
                    .iter()
                    .map(|bnd| quote!( #rt::TermBuilder::encode_to_val(#bnd) ));
                quote!( #name::#vid { #(#binds),* } =>
                    b.tuple(::std::vec![ #rt::Val::Atom(#tag.to_string()), #(#vals),* ]), )
            }
        }
    });
    quote!( match self { #(#arms)* } )
}

// ===========================================================================
// #[derive(Decode)] / #[derive(DecodeRef)]
// ===========================================================================

#[proc_macro_derive(Decode, attributes(term))]
pub fn derive_decode(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_decode(input, Mode::Owned)
        .unwrap_or_else(|e| e.to_compile_error())
        .into()
}

#[proc_macro_derive(DecodeRef, attributes(term))]
pub fn derive_decode_ref(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    expand_decode(input, Mode::Ref)
        .unwrap_or_else(|e| e.to_compile_error())
        .into()
}

#[derive(Clone, Copy, PartialEq)]
enum Mode {
    Owned,
    Ref,
}

impl Mode {
    fn trait_path(self, rt: &TokenStream2, life: &Lifetime) -> TokenStream2 {
        match self {
            Mode::Owned => quote!(#rt::Decode),
            Mode::Ref => quote!(#rt::DecodeRef<#life>),
        }
    }
    fn method(self) -> Ident {
        match self {
            Mode::Owned => format_ident!("decode"),
            Mode::Ref => format_ident!("decode_ref"),
        }
    }
}

fn expand_decode(input: DeriveInput, mode: Mode) -> syn::Result<TokenStream2> {
    let cfg = parse_term_cfg(&input.attrs)?;
    let rt = rt();
    let name = &input.ident;

    // Resolve the source lifetime for DecodeRef: reuse an existing one
    // (`Borrowed<'a>` -> `impl<'a> DecodeRef<'a> for Borrowed<'a>`) or inject.
    let (life, inject) = match input.generics.lifetimes().next() {
        Some(lt) => (lt.lifetime.clone(), false),
        None => (Lifetime::new("'__de", Span::call_site()), true),
    };

    let mut impl_generics_src = input.generics.clone();
    if mode == Mode::Ref && inject {
        impl_generics_src
            .params
            .insert(0, GenericParam::Lifetime(LifetimeParam::new(life.clone())));
    }
    let trait_path = mode.trait_path(&rt, &life);
    bound_type_params(&mut impl_generics_src, &trait_path);

    let (impl_g, _, _) = impl_generics_src.split_for_impl();
    let (_, ty_g, where_c) = input.generics.split_for_impl();
    let method = mode.method();
    let arg_ty = match mode {
        Mode::Owned => quote!(#rt::TermRef<'_>),
        Mode::Ref => quote!(#rt::TermRef<#life>),
    };

    let body = match &input.data {
        Data::Struct(s) => decode_struct_body(&cfg, name, &s.fields, mode, &rt)?,
        Data::Enum(e) => {
            if cfg.untagged {
                decode_untagged_body(name, &e.variants, mode, &rt)?
            } else {
                decode_enum_body(name, &e.variants, mode, &rt)?
            }
        }
        Data::Union(_) => {
            return Err(syn::Error::new_spanned(
                name,
                "decode cannot be derived for unions",
            ))
        }
    };

    Ok(quote! {
        impl #impl_g #trait_path for #name #ty_g #where_c {
            fn #method(t: #arg_ty) -> ::core::result::Result<Self, #rt::ConvError> {
                #body
            }
        }
    })
}

fn field_decode_expr(mode: Mode, ty: &Type, src: TokenStream2, rt: &TokenStream2) -> TokenStream2 {
    let trait_path = match mode {
        Mode::Owned => quote!(<#ty as #rt::Decode>),
        Mode::Ref => quote!(<#ty as #rt::DecodeRef>),
    };
    let method = mode.method();
    quote!( #trait_path::#method(#src)? )
}

fn decode_struct_body(
    cfg: &TermCfg,
    name: &Ident,
    fields: &Fields,
    mode: Mode,
    rt: &TokenStream2,
) -> syn::Result<TokenStream2> {
    let named = matches!(fields, Fields::Named(_));
    if named && !cfg.tuple {
        let inits = fields.iter().map(|f| {
            let id = f.ident.as_ref().unwrap();
            let key = id.to_string();
            if let Some(inner) = option_inner(&f.ty) {
                let inner_decode = field_decode_expr(mode, inner, quote!(__t), rt);
                quote! {
                    #id: match __m.get_opt(#key) {
                        ::core::option::Option::Some(__t) =>
                            ::core::option::Option::Some(#inner_decode),
                        ::core::option::Option::None => ::core::option::Option::None,
                    }
                }
            } else {
                let dec = field_decode_expr(mode, &f.ty, quote!(__m.get(#key)?), rt);
                quote!( #id: #dec )
            }
        });
        Ok(quote! {
            let __m = t.as_map()?;
            ::core::result::Result::Ok(#name { #(#inits),* })
        })
    } else {
        // tagged tuple: [tag, field0, field1, ..]
        let tag = cfg
            .tag
            .clone()
            .unwrap_or_else(|| to_snake(&name.to_string()));
        let inits = fields.iter().enumerate().map(|(i, f)| {
            let pos = i + 1; // slot 0 is the tag
            let dec = field_decode_expr(mode, &f.ty, quote!(__tup.elem(#pos)?), rt);
            match &f.ident {
                Some(id) => quote!( #id: #dec ),
                None => dec,
            }
        });
        let ctor = if named {
            quote!( #name { #(#inits),* } )
        } else {
            quote!( #name( #(#inits),* ) )
        };
        Ok(quote! {
            let __tup = t.as_tuple()?;
            if __tup.tag()? != #tag {
                return ::core::result::Result::Err(
                    #rt::ConvError::new(::std::format!("expected tag `{}`", #tag)));
            }
            ::core::result::Result::Ok(#ctor)
        })
    }
}

fn decode_enum_body(
    name: &Ident,
    variants: &Punctuated<syn::Variant, Token![,]>,
    mode: Mode,
    rt: &TokenStream2,
) -> syn::Result<TokenStream2> {
    let mut atom_arms = Vec::new();
    let mut tuple_arms = Vec::new();

    for v in variants {
        let vid = &v.ident;
        let tag = to_snake(&vid.to_string());
        match &v.fields {
            Fields::Unit => {
                atom_arms.push(quote!( #tag => return ::core::result::Result::Ok(#name::#vid), ));
            }
            Fields::Unnamed(u) => {
                let decs = (0..u.unnamed.len()).map(|i| {
                    let pos = i + 1;
                    let ty = &u.unnamed[i].ty;
                    field_decode_expr(mode, ty, quote!(__tup.elem(#pos)?), rt)
                });
                tuple_arms.push(quote!( #tag =>
                    return ::core::result::Result::Ok(#name::#vid( #(#decs),* )), ));
            }
            Fields::Named(n) => {
                let inits = n.named.iter().enumerate().map(|(i, f)| {
                    let pos = i + 1;
                    let id = f.ident.as_ref().unwrap();
                    let dec = field_decode_expr(mode, &f.ty, quote!(__tup.elem(#pos)?), rt);
                    quote!( #id: #dec )
                });
                tuple_arms.push(quote!( #tag =>
                    return ::core::result::Result::Ok(#name::#vid { #(#inits),* }), ));
            }
        }
    }

    Ok(quote! {
        if let ::core::result::Result::Ok(__a) = t.as_atom_str() {
            match __a { #(#atom_arms)* _ => {} }
        }
        if let ::core::result::Result::Ok(__tup) = t.as_tuple() {
            if let ::core::result::Result::Ok(__tag) = __tup.tag() {
                match __tag { #(#tuple_arms)* _ => {} }
            }
        }
        ::core::result::Result::Err(#rt::ConvError::no_variant("enum"))
    })
}

fn decode_untagged_body(
    name: &Ident,
    variants: &Punctuated<syn::Variant, Token![,]>,
    mode: Mode,
    rt: &TokenStream2,
) -> syn::Result<TokenStream2> {
    let mut tries = Vec::new();
    for v in variants {
        let vid = &v.ident;
        let Fields::Unnamed(u) = &v.fields else {
            return Err(syn::Error::new_spanned(
                vid,
                "`#[term(untagged)]` variants must be newtype (exactly one \
                 unnamed field), e.g. `Plan(PlanRoute)`: the wire term is \
                 decoded structurally into the inner type, so there is nothing \
                 to name.",
            ));
        };
        if u.unnamed.len() != 1 {
            return Err(syn::Error::new_spanned(
                vid,
                "`#[term(untagged)]` variants must have exactly one field",
            ));
        }
        let ty = &u.unnamed[0].ty;
        let dec = match mode {
            Mode::Owned => quote!(<#ty as #rt::Decode>::decode(t)),
            Mode::Ref => quote!(<#ty as #rt::DecodeRef>::decode_ref(t)),
        };
        // First-match semantics (02/04): try each variant in declaration order.
        tries.push(quote! {
            if let ::core::result::Result::Ok(__v) = #dec {
                return ::core::result::Result::Ok(#name::#vid(__v));
            }
        });
    }
    Ok(quote! {
        #(#tries)*
        ::core::result::Result::Err(#rt::ConvError::no_variant("untagged"))
    })
}

// ===========================================================================
// #[beam_module("Elixir.Mod")] + #[import] / #[import(inline)]
// ===========================================================================

/// The attribute-macro input: `[pub] mod NAME { <ForeignItemFn>* }`. Using
/// `ForeignItemFn` is deliberate -- it accepts the doc's body-less signature
/// grammar (`fn f(..) -> ..;`).
struct BeamModule {
    vis: Visibility,
    name: Ident,
    fns: Vec<ForeignItemFn>,
}

impl syn::parse::Parse for BeamModule {
    fn parse(input: syn::parse::ParseStream) -> syn::Result<Self> {
        let vis: Visibility = input.parse()?;
        input.parse::<Token![mod]>()?;
        let name: Ident = input.parse()?;
        let content;
        syn::braced!(content in input);
        let mut fns = Vec::new();
        while !content.is_empty() {
            fns.push(content.parse::<ForeignItemFn>()?);
        }
        Ok(BeamModule { vis, name, fns })
    }
}

fn validate_module_string(lit: &LitStr) -> syn::Result<()> {
    let s = lit.value();
    let ok = is_valid_module(&s);
    if ok {
        Ok(())
    } else {
        Err(syn::Error::new_spanned(
            lit,
            format!(
                "invalid BEAM module name {s:?}: expected an Elixir module \
                 (`Elixir.Foo.Bar`) or a lowercase Erlang atom (`my_mod`)"
            ),
        ))
    }
}

fn is_valid_module(s: &str) -> bool {
    if s.is_empty() || s.contains(char::is_whitespace) {
        return false;
    }
    if let Some(rest) = s.strip_prefix("Elixir.") {
        if rest.is_empty() {
            return false;
        }
        return rest.split('.').all(|seg| {
            let mut cs = seg.chars();
            matches!(cs.next(), Some(c) if c.is_ascii_uppercase())
                && cs.all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
    }
    // lowercase erlang atom
    let mut cs = s.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_lowercase())
        && cs.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@')
}

struct ImportCfg {
    inline: bool,
}

/// Parse `#[import]` / `#[import(inline)]`. Recognizes `inline` and `eval`
/// (the two rungs) and rejects both-at-once and unknown options.
fn parse_import_attr(attr: &syn::Attribute) -> syn::Result<ImportCfg> {
    let mut inline = false;
    let mut eval = false;
    if matches!(attr.meta, syn::Meta::Path(_)) {
        return Ok(ImportCfg { inline: false }); // bare #[import] == eval (Rung 0)
    }
    attr.parse_nested_meta(|meta| {
        if meta.path.is_ident("inline") {
            inline = true;
            Ok(())
        } else if meta.path.is_ident("eval") {
            eval = true;
            Ok(())
        } else {
            Err(meta.error(
                "unknown `#[import]` option; expected `inline` (Rung 1, \
                 in-process apply) or nothing (Rung 0, eval-backed)",
            ))
        }
    })?;
    if inline && eval {
        return Err(syn::Error::new_spanned(
            attr,
            "`inline` and `eval` are mutually exclusive import rungs: `inline` \
             runs the callee on your stack (Rung 1), `eval` spawns a \
             crash-isolated helper (Rung 0). Pick one.",
        ));
    }
    Ok(ImportCfg { inline })
}

fn check_import_signature(f: &ForeignItemFn) -> syn::Result<()> {
    let sig = &f.sig;
    if let Some(a) = &sig.asyncness {
        return Err(syn::Error::new_spanned(
            a,
            "imported functions cannot be `async`: the eval/apply hop is \
             driven by the runtime, not an async executor. Return a value; \
             suspension is the runtime's job.",
        ));
    }
    if let Some(rcv) = sig.receiver() {
        return Err(syn::Error::new_spanned(
            rcv,
            "imported functions cannot take `self`: a BEAM import is a free \
             MFA, not a method. Declare it as a free function.",
        ));
    }
    if !sig.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            &sig.generics,
            "imported functions cannot be generic: the MFA arity must be known \
             at registration time.",
        ));
    }
    Ok(())
}

/// Split a return type into (`ok_type`, `err_type`). `Result<T, E>` ->
/// `(T, E)`; a bare `T` -> `(T, ::consumer::NoError)`; no return -> `((), NoError)`.
fn split_return(ret: &ReturnType, rt: &TokenStream2) -> (TokenStream2, TokenStream2) {
    let no_err = quote!(#rt::NoError);
    match ret {
        ReturnType::Default => (quote!(()), no_err),
        ReturnType::Type(_, ty) => {
            if let Type::Path(tp) = ty.as_ref() {
                if let Some(seg) = tp.path.segments.last() {
                    if seg.ident == "Result" {
                        if let syn::PathArguments::AngleBracketed(args) = &seg.arguments {
                            let types: Vec<&Type> = args
                                .args
                                .iter()
                                .filter_map(|a| match a {
                                    syn::GenericArgument::Type(t) => Some(t),
                                    _ => None,
                                })
                                .collect();
                            if types.len() == 2 {
                                let ok = types[0];
                                let err = types[1];
                                return (quote!(#ok), quote!(#err));
                            }
                        }
                    }
                }
            }
            (quote!(#ty), no_err)
        }
    }
}

#[proc_macro_attribute]
pub fn beam_module(attr: TokenStream, item: TokenStream) -> TokenStream {
    let lit = parse_macro_input!(attr as LitStr);
    let module = parse_macro_input!(item as BeamModule);
    expand_beam_module(lit, module)
        .unwrap_or_else(|e| e.to_compile_error())
        .into()
}

fn expand_beam_module(lit: LitStr, module: BeamModule) -> syn::Result<TokenStream2> {
    validate_module_string(&lit)?;
    let rt = rt();
    let module_str = lit.value();
    let mod_name = &module.name;
    let mod_vis = &module.vis;

    let mut items = Vec::new();
    for f in &module.fns {
        let import_attr = f
            .attrs
            .iter()
            .find(|a| a.path().is_ident("import"))
            .ok_or_else(|| {
                syn::Error::new_spanned(
                    &f.sig.ident,
                    "every function inside `#[beam_module]` must carry `#[import]` \
                     or `#[import(inline)]`",
                )
            })?;
        let cfg = parse_import_attr(import_attr)?;
        check_import_signature(f)?;

        let fn_name = &f.sig.ident;
        let fn_str = fn_name.to_string();

        // typed inputs (already receiver-free per check)
        let args: Vec<(&syn::PatType,)> = f
            .sig
            .inputs
            .iter()
            .filter_map(|a| match a {
                syn::FnArg::Typed(pt) => Some((pt,)),
                syn::FnArg::Receiver(_) => None,
            })
            .collect();
        let arity = args.len() as u32;

        let arg_decls = args.iter().map(|(pt,)| {
            let pat = &pt.pat;
            let ty = &pt.ty;
            quote!( #pat: #ty )
        });
        let arg_encodes = args.iter().map(|(pt,)| {
            let pat = &pt.pat;
            quote!( #rt::TermBuilder::encode_to_val(&#pat) )
        });

        let (ok_ty, err_ty) = split_return(&f.sig.output, &rt);
        let inline = cfg.inline;
        let static_name = format_ident!("{}_IMPORT", fn_str.to_uppercase());

        items.push(quote! {
            #[allow(non_upper_case_globals)]
            pub static #static_name: #rt::BeamImportRegistration = #rt::BeamImportRegistration {
                module: #module_str,
                function: #fn_str,
                arity: #arity,
                inline: #inline,
            };

            pub fn #fn_name(
                env: & #rt::Env,
                #(#arg_decls),*
            ) -> ::core::result::Result<#ok_ty, #rt::ImportError<#err_ty>> {
                let __args = [ #(#arg_encodes),* ];
                env.invoke_import(&#static_name, &__args)
            }
        });
    }

    Ok(quote! {
        #mod_vis mod #mod_name {
            // import caller-scope types (Policy, RulesError, ..) named in the
            // import signatures.
            #[allow(unused_imports)]
            use super::*;

            #(#items)*
        }
    })
}
