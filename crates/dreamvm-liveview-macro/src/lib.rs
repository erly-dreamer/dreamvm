//! Compile-time macros for the Rust LiveView surface.
//!
//! [`heex!`] compiles an inline HEEx-style template into the
//! `Phoenix.LiveView.Rendered` static/dynamic split at Rust build time,
//! producing a `&'static Template<Assigns>` whose slots read typed fields.
//! `#[derive(LiveEvent)]` maps `phx-*` event names and string-keyed payload
//! maps onto a Rust enum.
//!
//! ```ignore
//! use dreamvm_liveview_macro::heex;
//!
//! struct CounterAssigns { count: i64 }
//!
//! // Expands to a `&'static Template<CounterAssigns>` whose slot reads
//! // `assigns.count`. A typo in the field name is an ordinary type error.
//! let tpl = heex!(CounterAssigns, r#"<div>Count: {@count}</div>"#);
//! ```
//!
//! Inside a slot, `{@field}` rewrites to `assigns.field`, so the field is
//! checked against the assigns type by rustc. General Rust expressions in
//! `{...}` are supported; their assign dependencies are the `@` references
//! they contain.
//!
//! Phoenix LiveView renders a template as a list of static segments with
//! dynamic slots interleaved (statics count one more than slots), records
//! which assign fields each slot reads so a re-render can skip unchanged
//! slots, and ships a fingerprint over the statics so the client can pair
//! a diff with a previously rendered tree. [`heex!`] reproduces that model
//! in Rust so a compiled view produces diffs the BEAM-side diff engine
//! accepts unchanged.
//!
//! # Entry points
//!
//! - [`heex!`]: compile an inline template into a static `Template`.
//! - [`LiveEvent`]: derive client-event decoding onto an enum.
//!
//! # Related crates
//!
//! - `dreamvm-liveview`: the trait, types, and runtime the generated code
//!   expands against. Application code depends on that crate rather than
//!   this one; the derive and template types live there.
//!
//! # Stance
//!
//! This is a proc-macro crate: it runs at build time and emits code that
//! references `::dreamvm_liveview` paths only. It has no runtime of its
//! own and carries no feature flags. The compiled template subset is flat:
//! dynamic slots emit escaped text, and conditional blocks, comprehensions,
//! and components are compile errors by construction.

use proc_macro::TokenStream;
use proc_macro2::TokenStream as TokenStream2;
use quote::{format_ident, quote};
use syn::parse::{Parse, ParseStream};
use syn::spanned::Spanned;
use syn::{Data, DeriveInput, Fields, LitStr, Token, Type, parse_macro_input};

// ---------------------------------------------------------------------------
// heex!
// ---------------------------------------------------------------------------

struct HeexInput {
    assigns: Type,
    template: LitStr,
}

impl Parse for HeexInput {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let assigns: Type = input.parse()?;
        input.parse::<Token![,]>()?;
        let template: LitStr = input.parse()?;
        Ok(Self { assigns, template })
    }
}

/// One parsed template segment.
enum Segment {
    Static(String),
    /// A dynamic slot: the Rust expression source (after `@field`
    /// rewriting) and the assign fields it referenced.
    Dynamic {
        expr: String,
        deps: Vec<String>,
    },
}

/// Compile an inline HEEx-subset template against a typed assigns struct.
///
/// ```ignore
/// heex!(CounterAssigns, r#"<div>Count: {@count}</div>"#)
/// ```
///
/// Expands to a `&'static Template<CounterAssigns>` whose slot reads
/// `assigns.count`; an unknown assign fails rustc's ordinary type check.
///
/// The compiled subset is flat: dynamic slots emit escaped text.
/// Conditional blocks, comprehensions, and components are rejected by
/// construction.
#[proc_macro]
pub fn heex(input: TokenStream) -> TokenStream {
    let HeexInput { assigns, template } = parse_macro_input!(input as HeexInput);
    let source = template.value();

    let segments = match parse_template(&source) {
        Ok(segments) => segments,
        Err(message) => {
            return syn::Error::new(template.span(), message)
                .to_compile_error()
                .into();
        }
    };

    let mut statics: Vec<String> = Vec::new();
    let mut pending_static = String::new();
    let mut slot_fns: Vec<TokenStream2> = Vec::new();
    let mut slot_entries: Vec<TokenStream2> = Vec::new();

    for segment in &segments {
        match segment {
            Segment::Static(text) => pending_static.push_str(text),
            Segment::Dynamic { expr, deps } => {
                statics.push(std::mem::take(&mut pending_static));
                let expr: syn::Expr = match syn::parse_str(expr) {
                    Ok(expr) => expr,
                    Err(error) => {
                        return syn::Error::new(
                            template.span(),
                            format!("invalid Rust expression in template slot: {error}"),
                        )
                        .to_compile_error()
                        .into();
                    }
                };
                let index = slot_fns.len();
                let fn_name = format_ident!("__dreamvm_heex_slot_{index}");
                slot_fns.push(quote! {
                    fn #fn_name(assigns: &#assigns) -> ::std::string::String {
                        ::dreamvm_liveview::html::render_slot(&(#expr))
                    }
                });
                let dep_literals = deps.iter().map(|d| quote!(#d));
                slot_entries.push(quote! {
                    ::dreamvm_liveview::template::Slot {
                        render: #fn_name,
                        deps: &[#(#dep_literals),*],
                    }
                });
            }
        }
    }
    statics.push(pending_static);

    let fingerprint = fingerprint(&statics) as i64;
    let root = has_single_root(&source);
    let static_literals = statics.iter().map(|s| quote!(#s));

    quote! {{
        #(#slot_fns)*
        static __DREAMVM_HEEX_TEMPLATE: ::dreamvm_liveview::template::Template<#assigns> =
            ::dreamvm_liveview::template::Template {
                statics: &[#(#static_literals),*],
                slots: &[#(#slot_entries),*],
                fingerprint: #fingerprint,
                root: #root,
            };
        &__DREAMVM_HEEX_TEMPLATE
    }}
    .into()
}

/// Split the template into static text and `{...}` dynamic slots.
///
/// Inside a slot, `@ident` is rewritten to `assigns.ident` and recorded as a
/// dependency. Brace nesting is respected so struct expressions and blocks
/// work; string literals inside slots may contain braces.
fn parse_template(source: &str) -> Result<Vec<Segment>, String> {
    let mut segments = Vec::new();
    let mut r#static = String::new();
    let mut chars = source.char_indices().peekable();

    while let Some((index, ch)) = chars.next() {
        if ch != '{' {
            r#static.push(ch);
            continue;
        }
        // Scan the balanced expression body.
        let mut depth = 1usize;
        let mut body = String::new();
        let mut in_str = false;
        let mut closed = false;
        for (_, ch) in chars.by_ref() {
            match ch {
                '"' => {
                    in_str = !in_str;
                    body.push(ch);
                }
                '{' if !in_str => {
                    depth += 1;
                    body.push(ch);
                }
                '}' if !in_str => {
                    depth -= 1;
                    if depth == 0 {
                        closed = true;
                        break;
                    }
                    body.push(ch);
                }
                _ => body.push(ch),
            }
        }
        if !closed {
            return Err(format!("unclosed '{{' at template byte offset {index}"));
        }
        let (expr, deps) = rewrite_assign_refs(&body)?;
        if !r#static.is_empty() || segments.is_empty() {
            segments.push(Segment::Static(std::mem::take(&mut r#static)));
        }
        segments.push(Segment::Dynamic { expr, deps });
    }
    if !r#static.is_empty() {
        segments.push(Segment::Static(r#static));
    }
    Ok(segments)
}

/// Rewrite `@ident` to `assigns.ident`, collecting the referenced fields.
fn rewrite_assign_refs(body: &str) -> Result<(String, Vec<String>), String> {
    let mut out = String::with_capacity(body.len() + 16);
    let mut deps: Vec<String> = Vec::new();
    let mut chars = body.char_indices().peekable();
    let mut in_str = false;

    while let Some((index, ch)) = chars.next() {
        if ch == '"' {
            in_str = !in_str;
            out.push(ch);
            continue;
        }
        if ch != '@' || in_str {
            out.push(ch);
            continue;
        }
        let mut ident = String::new();
        while let Some((_, c)) = chars.peek() {
            if c.is_ascii_alphanumeric() || *c == '_' {
                ident.push(*c);
                chars.next();
            } else {
                break;
            }
        }
        if ident.is_empty() || ident.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return Err(format!(
                "'@' at slot byte offset {index} is not followed by an assign name"
            ));
        }
        out.push_str("assigns.");
        out.push_str(&ident);
        if !deps.iter().any(|d| d == &ident) {
            deps.push(ident);
        }
    }
    Ok((out, deps))
}

/// FNV-1a 64 over the static segments with length framing. Only equality
/// matters to `Phoenix.LiveView.Diff`; this stays stable across builds for
/// identical statics and changes whenever the static structure changes.
fn fingerprint(statics: &[String]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut mix = |byte: u8| {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    };
    for text in statics {
        for byte in (text.len() as u64).to_le_bytes() {
            mix(byte);
        }
        for byte in text.bytes() {
            mix(byte);
        }
    }
    hash
}

/// Whether the template has exactly one top-level element, ignoring dynamic
/// slots (v0.8 dynamics are escaped text and cannot open or close tags).
/// Mirrors the `root: true` bit `Phoenix.LiveView.Engine` computes.
fn has_single_root(source: &str) -> bool {
    const VOID: &[&str] = &[
        "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source",
        "track", "wbr",
    ];
    let trimmed = source.trim();
    if !trimmed.starts_with('<') {
        return false;
    }
    let mut depth: i64 = 0;
    let mut roots = 0usize;
    let mut rest = trimmed;
    while let Some(open) = rest.find('<') {
        // Skip non-tag text between tags; text at depth 0 breaks single-root.
        if depth == 0 && rest[..open].trim() != "" {
            return false;
        }
        let Some(close) = rest[open..].find('>') else {
            return false;
        };
        let tag = &rest[open + 1..open + close];
        rest = &rest[open + close + 1..];
        if tag.starts_with('!') || tag.starts_with('?') {
            continue;
        }
        if let Some(name) = tag.strip_prefix('/') {
            let _ = name;
            depth -= 1;
            if depth == 0 {
                roots += 1;
            }
            if depth < 0 {
                return false;
            }
            continue;
        }
        let name: String = tag
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric() || *c == '-')
            .collect();
        let self_closing = tag.trim_end().ends_with('/') || VOID.contains(&name.as_str());
        if self_closing {
            if depth == 0 {
                roots += 1;
            }
            continue;
        }
        depth += 1;
    }
    depth == 0 && roots == 1 && rest.trim().is_empty()
}

// ---------------------------------------------------------------------------
// #[derive(LiveEvent)]
// ---------------------------------------------------------------------------

/// Map `phx-*` event names and payload maps onto an enum.
///
/// A unit variant matches an event with no decoded fields. A named variant
/// decodes each field from the client payload map, whose keys are strings
/// (Phoenix event params are string-keyed, so this does not reuse the
/// atom-keyed struct codec). Variant names convert to snake_case event
/// names; `#[live_event(rename = "...")]` overrides.
///
/// # Panics
///
/// Never panics on any input `syn` accepts: the internal `expect` reads
/// `field.ident` inside a `Fields::Named` arm, and `syn` guarantees every
/// field of a `Fields::Named` variant has `ident: Some(_)` (only
/// `Fields::Unnamed` fields lack one).
#[proc_macro_derive(LiveEvent, attributes(live_event))]
pub fn derive_live_event(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    let Data::Enum(data) = &input.data else {
        return syn::Error::new(input.span(), "LiveEvent can only be derived for enums")
            .to_compile_error()
            .into();
    };
    let enum_name = &input.ident;

    let mut arms: Vec<TokenStream2> = Vec::new();
    let mut known: Vec<String> = Vec::new();
    for variant in &data.variants {
        let variant_name = &variant.ident;
        let event_name = match live_event_rename(&variant.attrs) {
            Ok(Some(rename)) => rename,
            Ok(None) => snake_case(&variant_name.to_string()),
            Err(error) => return error.to_compile_error().into(),
        };
        if known.contains(&event_name) {
            return syn::Error::new(
                variant.span(),
                format!("duplicate event name {event_name:?}"),
            )
            .to_compile_error()
            .into();
        }
        known.push(event_name.clone());
        let arm = match &variant.fields {
            Fields::Unit => quote! {
                #event_name => ::std::result::Result::Ok(#enum_name::#variant_name),
            },
            Fields::Named(fields) => {
                let decodes = fields.named.iter().map(|field| {
                    let ident = field.ident.as_ref().expect("named field");
                    let key = ident.to_string();
                    quote! {
                        #ident: ::dreamvm_liveview::event::decode_payload_field(
                            &payload, #key,
                        )?,
                    }
                });
                quote! {
                    #event_name => ::std::result::Result::Ok(#enum_name::#variant_name {
                        #(#decodes)*
                    }),
                }
            }
            Fields::Unnamed(_) => {
                return syn::Error::new(
                    variant.span(),
                    "LiveEvent variants are unit or named; \
                     tuple variants have no payload keys to decode from",
                )
                .to_compile_error()
                .into();
            }
        };
        arms.push(arm);
    }

    quote! {
        impl ::dreamvm_liveview::event::LiveEvent for #enum_name {
            fn decode_event(
                name: &str,
                payload: &::dreamvm_liveview::event::Payload<'_>,
            ) -> ::std::result::Result<Self, ::dreamvm_liveview::view::ViewError> {
                match name {
                    #(#arms)*
                    other => ::std::result::Result::Err(
                        ::dreamvm_liveview::view::ViewError::unknown_event(other),
                    ),
                }
            }
        }
    }
    .into()
}

fn live_event_rename(attrs: &[syn::Attribute]) -> syn::Result<Option<String>> {
    for attr in attrs {
        if !attr.path().is_ident("live_event") {
            continue;
        }
        let mut rename = None;
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("rename") {
                let value: LitStr = meta.value()?.parse()?;
                rename = Some(value.value());
                Ok(())
            } else {
                Err(meta.error("expected `rename = \"...\"`"))
            }
        })?;
        return Ok(rename);
    }
    Ok(None)
}

fn snake_case(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    for (index, ch) in name.chars().enumerate() {
        if ch.is_ascii_uppercase() {
            if index != 0 {
                out.push('_');
            }
            out.push(ch.to_ascii_lowercase());
        } else {
            out.push(ch);
        }
    }
    out
}
