//! Compile-time flat templates and typed protocols for `dreamvm-liveview`.
use proc_macro::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::{Data, DeriveInput, Fields, LitStr, Token, Type, parse_macro_input};

struct TemplateInput {
    assigns: Type,
    source: LitStr,
}
impl Parse for TemplateInput {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let assigns = input.parse()?;
        input.parse::<Token![,]>()?;
        Ok(Self {
            assigns,
            source: input.parse()?,
        })
    }
}

/// Compile flat HTML with escaped `{@field}` dynamics against an assigns type.
/// Unknown fields fail Rust's ordinary field checking. Blocks and arbitrary
/// expressions are rejected rather than approximated as HEEx.
#[proc_macro]
pub fn heex(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as TemplateInput);
    compile_template(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
fn compile_template(input: TemplateInput) -> syn::Result<proc_macro2::TokenStream> {
    let TemplateInput { assigns, source } = input;
    let text = source.value();
    let lower = text.to_ascii_lowercase();
    if text.contains('{')
        && (lower.contains("<!--")
            || ["script", "style", "textarea", "title"]
                .iter()
                .any(|tag| lower.contains(&format!("<{tag}"))))
    {
        return Err(syn::Error::new_spanned(
            &source,
            "dynamic slots in comments or raw-text elements are unsupported",
        ));
    }
    let mut rest = text.as_str();
    let mut statics = Vec::new();
    let mut fields = Vec::new();
    while let Some(start) = rest.find('{') {
        let offset = text.len() - rest.len() + start;
        if inside_tag(&text[..offset]) {
            return Err(syn::Error::new_spanned(
                &source,
                "dynamic slots are supported only in HTML text, not tags or attributes",
            ));
        }
        statics.push(&rest[..start]);
        let Some(end) = rest[start..].find('}') else {
            return Err(syn::Error::new_spanned(&source, "unclosed template slot"));
        };
        let slot = rest[start + 1..start + end].trim();
        let Some(field) = slot.strip_prefix('@') else {
            return Err(syn::Error::new_spanned(
                &source,
                "only {@field} text slots are supported",
            ));
        };
        fields.push(
            syn::parse_str::<syn::Ident>(field).map_err(|_| {
                syn::Error::new_spanned(&source, "expected an assigns field after @")
            })?,
        );
        rest = &rest[start + end + 1..];
    }
    if rest.contains('}') {
        return Err(syn::Error::new_spanned(
            &source,
            "unexpected closing template brace",
        ));
    }
    statics.push(rest);
    let names: Vec<_> = fields.iter().map(ToString::to_string).collect();
    // Length framing distinguishes static segment boundaries.
    let mut fingerprint = 0xcbf29ce484222325u64;
    for segment in &statics {
        for byte in (segment.len() as u64)
            .to_le_bytes()
            .into_iter()
            .chain(segment.bytes())
        {
            fingerprint = (fingerprint ^ u64::from(byte)).wrapping_mul(0x100000001b3);
        }
    }
    Ok(quote! {
        &::dreamvm_liveview::Template::<#assigns> {
            statics: &[#(#statics),*],
            fingerprint: #fingerprint,
            slots: &[#(::dreamvm_liveview::Slot {
                field: #names,
                render: |assigns: &#assigns| ::dreamvm_liveview::html::escaped(&assigns.#fields),
            }),*],
        }
    })
}

// Only locate lexical tag boundaries. This is not an HTML parser: the
// supported subset excludes comment and raw-text dynamics before this scan.
fn inside_tag(prefix: &str) -> bool {
    let mut tag = false;
    let mut quote = None;
    for ch in prefix.chars() {
        match (tag, quote, ch) {
            (false, _, '<') => tag = true,
            (true, Some(open), close) if open == close => quote = None,
            (true, None, '\'' | '"') => quote = Some(ch),
            (true, None, '>') => tag = false,
            _ => {}
        }
    }
    tag
}

/// Decode a named-field assigns struct from the socket's atom-keyed map.
#[proc_macro_derive(Assigns)]
pub fn assigns(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    derive_assigns(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
fn derive_assigns(input: DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let name = input.ident;
    let Data::Struct(data) = input.data else {
        return Err(syn::Error::new_spanned(
            name,
            "Assigns requires a named-field struct",
        ));
    };
    let Fields::Named(fields) = data.fields else {
        return Err(syn::Error::new_spanned(
            name,
            "Assigns requires named fields",
        ));
    };
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            name,
            "Assigns does not support generic structs",
        ));
    }
    let fields: Vec<_> = fields
        .named
        .iter()
        .map(|field| field.ident.as_ref().unwrap())
        .collect();
    let keys: Vec<_> = fields.iter().map(ToString::to_string).collect();
    Ok(quote! {
        impl ::dreamvm_liveview::Assigns for #name {
            fn decode(payload: ::dreamvm_liveview::Payload<'_>) -> Result<Self, ::dreamvm_liveview::ViewError> {
                Ok(Self { #(#fields: payload.assign(#keys)?),* })
            }
            fn fields(&self) -> Vec<(&'static str, ::dreamvm_liveview::Value)> {
                vec![#((#keys, ::dreamvm_liveview::Value::from(self.#fields.clone()))),*]
            }
        }
    })
}

/// Dispatch client event names onto unit or named-field enum variants.
/// Named fields decode only their selected string-keyed payload values.
#[proc_macro_derive(LiveEvent, attributes(live_event))]
pub fn event(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    derive_event(input)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
fn derive_event(input: DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let name = input.ident;
    let Data::Enum(data) = input.data else {
        return Err(syn::Error::new_spanned(name, "LiveEvent requires an enum"));
    };
    let mut arms = Vec::new();
    for variant in data.variants {
        let ident = variant.ident;
        let mut key = String::new();
        for (index, ch) in ident.to_string().chars().enumerate() {
            if ch.is_uppercase() && index != 0 {
                key.push('_');
            }
            key.extend(ch.to_lowercase());
        }
        for attr in variant
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident("live_event"))
        {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    key = meta.value()?.parse::<LitStr>()?.value();
                    Ok(())
                } else {
                    Err(meta.error("expected rename"))
                }
            })?;
        }
        let body = match variant.fields {
            Fields::Unit => quote! { Self::#ident },
            Fields::Named(fields) => {
                let fields: Vec<_> = fields
                    .named
                    .iter()
                    .map(|f| f.ident.as_ref().unwrap())
                    .collect();
                let keys: Vec<_> = fields.iter().map(ToString::to_string).collect();
                quote! { Self::#ident { #(#fields: payload.get(#keys)?),* } }
            }
            Fields::Unnamed(_) => {
                return Err(syn::Error::new_spanned(
                    ident,
                    "event variants require unit or named fields",
                ));
            }
        };
        arms.push(quote! { #key => Ok(#body) });
    }
    Ok(quote! {
        impl ::dreamvm_liveview::LiveEvent for #name {
            fn decode(name: &str, payload: ::dreamvm_liveview::Payload<'_>) -> Result<Self, ::dreamvm_liveview::ViewError> {
                let _ = &payload;
                match name { #(#arms,)* _ => Err(::dreamvm_liveview::ViewError::UnknownEvent) }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_nontext_slots_even_when_attributes_contain_angle_brackets() {
        for source in [
            "<div class={@label}>value</div>",
            "<div title=\">\" class=\"{@label}\">value</div>",
            "<script>{@label}</script>",
            "<!-- {@label} -->",
        ] {
            let input = TemplateInput {
                assigns: syn::parse_quote!(Assigns),
                source: LitStr::new(source, proc_macro2::Span::call_site()),
            };
            assert!(compile_template(input).is_err(), "accepted {source}");
        }
    }
}
