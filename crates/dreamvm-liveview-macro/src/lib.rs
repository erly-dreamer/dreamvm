#![forbid(unsafe_code)]
//! Checked structural templates and typed protocols for `dreamvm-liveview`.
use heck::ToSnakeCase;
use proc_macro::TokenStream;
use quote::quote;
use syn::ext::IdentExt;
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
        let source = input.parse()?;
        if !input.is_empty() {
            return Err(input.error("expected an assigns type and one template string"));
        }
        Ok(Self { assigns, source })
    }
}

/// Compile HTML/SVG with typed `{@field}` text, component and row slots.
///
/// An attribute slot occupies the entire value (`disabled={@busy}`). Supported
/// attributes select an encoder for escaped text, boolean presence, local routes
/// or checked SVG geometry. Quoted/interpolated values, arbitrary expressions,
/// dynamic event names and executable contexts are rejected at expansion time.
/// Unknown fields and incompatible field types fail ordinary Rust type checking.
/// Script/style and legacy raw-text elements are rejected even when static; load
/// assets in the application layout. SVG uses an explicit geometry/text element
/// set; title/desc support text only and foreignObject is unsupported.
#[proc_macro]
pub fn heex(input: TokenStream) -> TokenStream {
    compile_template(parse_macro_input!(input as TemplateInput))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

/// Compile an SVG fragment for insertion inside an existing SVG element.
///
/// Unlike heex!, root elements and root slots start in SVG context. No wrapper
/// is emitted. The same typed geometry, escaping, bounds and component protocol
/// apply. SVG fragments are rejected in HTML and text-only title/desc slots.
#[proc_macro]
pub fn heex_svg(input: TokenStream) -> TokenStream {
    compile_template_in(parse_macro_input!(input as TemplateInput), true)
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Context {
    Text,
    Svg,
    TextOnly,
    AttributeText,
    Boolean,
    Route,
    Number,
    ViewBox,
    Translate,
}
impl Context {
    fn helper(self) -> proc_macro2::Ident {
        syn::Ident::new(
            match self {
                Self::Text | Self::Svg | Self::TextOnly => "render_content",
                Self::AttributeText => "attribute_text",
                Self::Boolean => "attribute_boolean",
                Self::Route => "attribute_route",
                Self::Number => "attribute_number",
                Self::ViewBox => "attribute_view_box",
                Self::Translate => "attribute_translate",
            },
            proc_macro2::Span::call_site(),
        )
    }
}
struct TemplateSlot {
    start: usize,
    end: usize,
    field: syn::Ident,
    context: Context,
    attribute: String,
}
struct ParsedTemplate<'a> {
    statics: Vec<&'a str>,
    slots: Vec<TemplateSlot>,
    root: bool,
}

fn compile_template(input: TemplateInput) -> syn::Result<proc_macro2::TokenStream> {
    compile_template_in(input, false)
}
fn compile_template_in(input: TemplateInput, svg: bool) -> syn::Result<proc_macro2::TokenStream> {
    let TemplateInput { assigns, source } = input;
    let text = source.value();
    let parsed =
        tokenize_in(&text, svg).map_err(|message| syn::Error::new_spanned(&source, message))?;
    let context = if svg { quote!(Svg) } else { quote!(Html) };
    let statics = parsed.statics;
    let root = parsed.root;
    // Frame segments and slot contexts: distinct attribute encoders are distinct
    // static trees even when their surrounding source segments happen to match.
    let mut fingerprint = 0xcbf29ce484222325u64;
    let mut hash = |bytes: &[u8]| {
        for byte in (bytes.len() as u64).to_le_bytes().iter().chain(bytes) {
            fingerprint = (fingerprint ^ u64::from(*byte)).wrapping_mul(0x100000001b3);
        }
    };
    for segment in &statics {
        hash(segment.as_bytes());
    }
    hash(&[u8::from(root)]);
    hash(&[u8::from(svg)]);
    let slots = parsed
        .slots
        .iter()
        .map(|slot| {
            let field = &slot.field;
            let key = field.unraw().to_string().to_snake_case();
            let helper = slot.context.helper();
            let attribute = &slot.attribute;
            hash(format!("{:?}:{}", slot.context, attribute).as_bytes());
            let content = match slot.context {
                Context::Text => Some(quote!(Html)),
                Context::Svg => Some(quote!(Svg)),
                Context::TextOnly => Some(quote!(TextOnly)),
                _ => None,
            };
            let render = match content {
                Some(context) => quote!(::dreamvm_liveview::#helper(
                    value, ::dreamvm_liveview::ContentContext::#context, budget,
                )),
                None => quote!(::dreamvm_liveview::#helper(value, #attribute, budget)),
            };
            quote! {
                ::dreamvm_liveview::Slot {
                    field: #key,
                    render: |assigns: &#assigns, budget| {
                        let value = &assigns.#field;
                        #render
                    },
                    project: |payload, budget| ::dreamvm_liveview::project_slot::<#assigns, _>(
                        payload, #key, |assigns: &#assigns| &assigns.#field,
                        |value, budget| #render, budget,
                    ),
                }
            }
        })
        .collect::<Vec<_>>();
    Ok(quote! {{
        #[allow(unexpected_cfgs)]
        const _: () = {
            #[cfg(dreamvm_dev_reload)]
            const __DREAMVM_DEV_TEMPLATE_FP: u64 = #fingerprint;
        };

        &::dreamvm_liveview::Template::<#assigns> {
            context: ::dreamvm_liveview::ContentContext::#context,
            statics: &[#(#statics),*],
            fingerprint: #fingerprint,
            root: #root,
            slots: &[#(#slots),*],
        }
    }})
}

#[derive(Debug)]
struct Element {
    name: String,
    svg: bool,
    raw_text: bool,
}
fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':')
}
fn is_void(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "param"
            | "source"
            | "track"
            | "wbr"
    )
}
fn raw_text(name: &str, svg: bool) -> bool {
    matches!(name, "script" | "style")
        || (!svg
            && matches!(
                name,
                "textarea"
                    | "title"
                    | "xmp"
                    | "iframe"
                    | "noembed"
                    | "noframes"
                    | "plaintext"
                    | "noscript"
                    | "math"
            ))
}
fn parse_slot(
    text: &str,
    start: usize,
    context: Context,
    attribute: String,
    slot_start: usize,
) -> Result<TemplateSlot, String> {
    let end = text[start..].find('}').ok_or("unclosed template slot")? + start;
    let expression = text[start + 1..end].trim();
    let field = expression
        .strip_prefix('@')
        .ok_or("only {@field} slots are supported; use typed components for conditional content")?;
    let field = syn::parse_str::<syn::Ident>(field)
        .map_err(|_| "expected one assigns field after @; template expressions are unsupported")?;
    Ok(TemplateSlot {
        start: slot_start,
        end: end + 1,
        field,
        context,
        attribute,
    })
}
fn attribute_context(name: &str, svg: bool) -> Result<Context, String> {
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), "id" | "class" | "title" | "name" | "value")
        || lower.starts_with("aria-")
        || lower.starts_with("data-")
        || lower.starts_with("phx-value-")
    {
        return Ok(Context::AttributeText);
    }
    if !svg
        && matches!(
            lower.as_str(),
            "disabled"
                | "checked"
                | "selected"
                | "required"
                | "multiple"
                | "readonly"
                | "autofocus"
                | "hidden"
                | "open"
                | "reversed"
                | "novalidate"
                | "formnovalidate"
                | "allowfullscreen"
                | "async"
                | "autoplay"
                | "controls"
                | "default"
                | "defer"
                | "inert"
                | "ismap"
                | "itemscope"
                | "loop"
                | "muted"
                | "nomodule"
                | "playsinline"
        )
    {
        return Ok(Context::Boolean);
    }
    if matches!(lower.as_str(), "href" | "action") {
        return Ok(Context::Route);
    }
    if svg {
        return match name {
            "x" | "y" | "x1" | "y1" | "x2" | "y2" | "width" | "height" | "cx" | "cy" | "r"
            | "rx" | "ry" => Ok(Context::Number),
            "viewBox" => Ok(Context::ViewBox),
            "transform" => Ok(Context::Translate),
            _ => Err(format!(
                "dynamic SVG attribute {name:?} is unsupported; use a reviewed typed geometry context or static palette classes"
            )),
        };
    }
    Err(format!(
        "dynamic attribute {name:?} is unsupported; executable contexts, arbitrary URLs and event names are not accepted"
    ))
}

/// Tokenize only the HTML/SVG structure needed to identify dynamic contexts.
/// Source markup stays literal; this never rewrites, repairs or evaluates HTML.
#[cfg(test)]
fn tokenize(text: &str) -> Result<ParsedTemplate<'_>, String> {
    tokenize_in(text, false)
}
fn tokenize_in(text: &str, outer_svg: bool) -> Result<ParsedTemplate<'_>, String> {
    let bytes = text.as_bytes();
    let mut index = 0;
    let mut stack: Vec<Element> = Vec::new();
    let mut slots = Vec::new();
    let mut root_elements = 0;
    let mut root_content = false;
    while index < bytes.len() {
        if let Some(element) = stack.last().filter(|element| element.raw_text) {
            let close = format!("</{}", element.name);
            let lower = text[index..].to_ascii_lowercase();
            let end = lower
                .find(&close)
                .ok_or_else(|| format!("unclosed raw-text element {}", element.name))?
                + index;
            if text[index..end].contains("{@") {
                return Err(format!(
                    "dynamic slots in {} content are unsupported",
                    element.name
                ));
            }
            index = end;
        }
        if text[index..].starts_with("<!--") {
            let end = text[index + 4..]
                .find("-->")
                .ok_or("unclosed HTML comment")?
                + index
                + 7;
            let body = &text[index + 4..end - 3];
            if body.starts_with(['>', '-']) || body.contains("--") {
                return Err("HTML comments must use the well-formed <!-- text --> subset".into());
            }
            if body.contains("{@") {
                return Err("dynamic slots in HTML comments are unsupported".into());
            }
            if stack.is_empty() {
                root_content = true;
            }
            index = end;
            continue;
        }
        if bytes[index] == b'<' {
            if text[index..].starts_with("<!") || text[index..].starts_with("<?") {
                return Err("markup declarations and processing instructions belong in the application layout".into());
            }
            index += 1;
            let closing = bytes.get(index) == Some(&b'/');
            if closing {
                index += 1;
            }
            let name_start = index;
            while bytes.get(index).is_some_and(|byte| is_name_byte(*byte)) {
                index += 1;
            }
            if index == name_start {
                return Err("expected a static HTML/SVG element name".into());
            }
            let name = text[name_start..index].to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext"
            ) {
                return Err(format!(
                    "element {name:?} is unsupported in Rust component templates; load assets in the application layout"
                ));
            }
            if closing {
                while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
                    index += 1;
                }
                if bytes.get(index) != Some(&b'>') {
                    return Err("closing tags cannot contain attributes or dynamics".into());
                }
                index += 1;
                let element = stack
                    .pop()
                    .ok_or_else(|| format!("unexpected closing element {name}"))?;
                if element.name != name {
                    return Err(format!(
                        "closing element {name} does not match {}",
                        element.name
                    ));
                }
                continue;
            }
            let svg = name == "svg" || stack.last().map_or(outer_svg, |element| element.svg);
            if stack.last().is_some_and(|element| {
                element.svg && matches!(element.name.as_str(), "title" | "desc")
            }) {
                return Err(
                    "SVG title and desc support escaped text only, not child elements".into(),
                );
            }
            if svg
                && !matches!(
                    name.as_str(),
                    "svg"
                        | "a"
                        | "g"
                        | "path"
                        | "line"
                        | "polyline"
                        | "polygon"
                        | "rect"
                        | "circle"
                        | "ellipse"
                        | "text"
                        | "tspan"
                        | "title"
                        | "desc"
                        | "defs"
                        | "marker"
                        | "clippath"
                )
            {
                return Err(format!(
                    "unsupported SVG element {name:?}; foreign-content integration is outside this template subset"
                ));
            }
            if !svg
                && !matches!(
                    name.as_str(),
                    "main"
                        | "section"
                        | "article"
                        | "aside"
                        | "header"
                        | "footer"
                        | "nav"
                        | "div"
                        | "span"
                        | "p"
                        | "a"
                        | "button"
                        | "input"
                        | "label"
                        | "form"
                        | "select"
                        | "option"
                        | "optgroup"
                        | "textarea"
                        | "fieldset"
                        | "legend"
                        | "datalist"
                        | "output"
                        | "progress"
                        | "meter"
                        | "table"
                        | "caption"
                        | "colgroup"
                        | "col"
                        | "thead"
                        | "tbody"
                        | "tfoot"
                        | "tr"
                        | "th"
                        | "td"
                        | "ul"
                        | "ol"
                        | "li"
                        | "dl"
                        | "dt"
                        | "dd"
                        | "pre"
                        | "code"
                        | "blockquote"
                        | "h1"
                        | "h2"
                        | "h3"
                        | "h4"
                        | "h5"
                        | "h6"
                        | "strong"
                        | "em"
                        | "b"
                        | "i"
                        | "u"
                        | "s"
                        | "small"
                        | "sub"
                        | "sup"
                        | "mark"
                        | "abbr"
                        | "cite"
                        | "q"
                        | "samp"
                        | "kbd"
                        | "var"
                        | "time"
                        | "address"
                        | "details"
                        | "summary"
                        | "dialog"
                        | "hr"
                        | "br"
                        | "wbr"
                        | "img"
                        | "figure"
                        | "figcaption"
                )
            {
                return Err(format!(
                    "unsupported HTML component element {name:?}; document and executable contexts belong in the application layout"
                ));
            }
            if stack.is_empty() {
                root_elements += 1;
            }
            let mut self_closing = false;
            loop {
                let whitespace_start = index;
                while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
                    index += 1;
                }
                match bytes.get(index) {
                    Some(b'>') => {
                        index += 1;
                        break;
                    }
                    Some(b'/') if bytes.get(index + 1) == Some(&b'>') => {
                        index += 2;
                        self_closing = true;
                        break;
                    }
                    None => return Err(format!("unclosed element {name}")),
                    _ => {}
                }
                if index == whitespace_start {
                    return Err("attributes must be separated by whitespace".into());
                }
                let attribute_start = index;
                while bytes.get(index).is_some_and(|byte| is_name_byte(*byte)) {
                    index += 1;
                }
                if index == attribute_start {
                    return Err(
                        "expected a static attribute name; attribute spreads are unsupported"
                            .into(),
                    );
                }
                let attribute = &text[attribute_start..index];
                let after_name = index;
                while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
                    index += 1;
                }
                if bytes.get(index) != Some(&b'=') {
                    index = after_name;
                    continue;
                }
                index += 1;
                while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
                    index += 1;
                }
                match bytes.get(index) {
                    Some(b'{') => {
                        let context = attribute_context(attribute, svg)?;
                        let slot = parse_slot(
                            text,
                            index,
                            context,
                            attribute.to_owned(),
                            whitespace_start,
                        )?;
                        index = slot.end;
                        slots.push(slot);
                    }
                    Some(quote @ (b'\'' | b'"')) => {
                        let quote = *quote;
                        index += 1;
                        let value_start = index;
                        while bytes.get(index).is_some_and(|byte| *byte != quote) {
                            index += 1;
                        }
                        if index == bytes.len() {
                            return Err(format!("unclosed value for attribute {attribute}"));
                        }
                        if text[value_start..index].contains(['{', '}']) {
                            return Err(format!(
                                "dynamic attribute {attribute:?} must occupy its complete unquoted value: {attribute}={{@field}}"
                            ));
                        }
                        index += 1;
                    }
                    Some(_) => {
                        let value_start = index;
                        while bytes
                            .get(index)
                            .is_some_and(|byte| !byte.is_ascii_whitespace() && *byte != b'>')
                        {
                            index += 1;
                        }
                        if value_start == index {
                            return Err(format!("missing value for attribute {attribute}"));
                        }
                        if text[value_start..index].contains(['{', '}']) {
                            return Err(format!(
                                "dynamic attribute {attribute:?} must occupy its complete value"
                            ));
                        }
                    }
                    None => return Err(format!("missing value for attribute {attribute}")),
                }
            }
            if self_closing && !svg && !is_void(&name) {
                return Err(format!(
                    "self-closing non-void HTML element {name:?} is unsupported"
                ));
            }
            if !self_closing && (svg || !is_void(&name)) {
                stack.push(Element {
                    raw_text: raw_text(&name, svg),
                    name,
                    svg,
                });
            }
        } else if bytes[index] == b'{' {
            if stack.is_empty() {
                root_content = true;
            }
            let context = match stack.last() {
                Some(element)
                    if element.svg && matches!(element.name.as_str(), "title" | "desc") =>
                {
                    Context::TextOnly
                }
                Some(element) if element.svg => Context::Svg,
                None if outer_svg => Context::Svg,
                _ => Context::Text,
            };
            let slot = parse_slot(text, index, context, String::new(), index)?;
            index = slot.end;
            slots.push(slot);
        } else if bytes[index] == b'}' {
            return Err("unexpected closing template brace".into());
        } else {
            if stack.is_empty() && !bytes[index].is_ascii_whitespace() {
                root_content = true;
            }
            // Keep the next scanner position at a UTF-8 boundary. Attribute
            // scans stop at ASCII delimiters, so their slices are also valid.
            index += text[index..]
                .chars()
                .next()
                .expect("index is within text")
                .len_utf8();
        }
    }
    if let Some(element) = stack.last() {
        return Err(format!("unclosed element {}", element.name));
    }
    let mut statics = Vec::with_capacity(slots.len() + 1);
    let mut previous = 0;
    for slot in &slots {
        statics.push(&text[previous..slot.start]);
        previous = slot.end;
    }
    statics.push(&text[previous..]);
    Ok(ParsedTemplate {
        statics,
        slots,
        // Lexical balance cannot prove HTML browser tree shape (implicit closing).
        root: {
            let _ = (root_elements, root_content);
            false
        },
    })
}

/// Decode a named-field assigns record from the socket's atom-keyed map.
///
/// Also implements the bounded `Field` record protocol, so the same struct can
/// be used in a stateless component, optional child or keyed row collection.
#[proc_macro_derive(Assigns)]
pub fn assigns(input: TokenStream) -> TokenStream {
    derive_assigns(parse_macro_input!(input as DeriveInput))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
fn validate_record_keys(fields: &syn::FieldsNamed) -> syn::Result<()> {
    let mut names = std::collections::HashSet::new();
    for field in &fields.named {
        let ident = field.ident.as_ref().expect("named field has an identifier");
        let key = ident.unraw().to_string().to_snake_case();
        if !names.insert(key.clone()) {
            return Err(syn::Error::new_spanned(
                ident,
                "record fields must have unique canonical snake-case keys",
            ));
        }
        if key.chars().count() > 255 {
            return Err(syn::Error::new_spanned(
                ident,
                "record field names must fit BEAM's 255-character atom limit",
            ));
        }
    }
    Ok(())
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
    validate_record_keys(&fields)?;
    let fields = fields
        .named
        .iter()
        .map(|field| field.ident.as_ref().unwrap())
        .collect::<Vec<_>>();
    let keys = fields
        .iter()
        .map(|field| field.unraw().to_string().to_snake_case())
        .collect::<Vec<_>>();
    Ok(quote! {
        impl ::dreamvm_liveview::Assigns for #name {
            fn decode(payload: ::dreamvm_liveview::Payload<'_>, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<Self, ::dreamvm_liveview::ViewError> {
                payload.ensure_map()?;
                budget.nested(|| {
                    Ok(Self { #(#fields: payload.assign(#keys, budget)?),* })
                })
            }
            fn fields(&self, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<Vec<(&'static str, ::dreamvm_liveview::Value)>, ::dreamvm_liveview::ViewError> {
                budget.nested(|| {
                    Ok(vec![#(::dreamvm_liveview::write_named_field(#keys, &self.#fields, budget)?),*])
                })
            }
        }
        impl ::dreamvm_liveview::Field for #name {
            fn read(value: ::dreamvm_liveview::MapValueRef<'_>, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<Self, ::dreamvm_liveview::ViewError> {
                if !value.is_map().map_err(|_| ::dreamvm_liveview::ViewError::ProjectionRefused)? {
                    return Err(::dreamvm_liveview::ViewError::InvalidField);
                }
                budget.nested(|| {
                    Ok(Self { #(#fields: ::dreamvm_liveview::read_named_field(&value, #keys, budget)?),* })
                })
            }
            fn write(&self, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<::dreamvm_liveview::Value, ::dreamvm_liveview::ViewError> {
                Ok(::dreamvm_liveview::Value::Record(<Self as ::dreamvm_liveview::Assigns>::fields(self, budget)?))
            }
        }
    })
}

/// Dispatch browser events and decode bounded native notification/continuation enums.
///
/// Unit variants use a snake-case atom on the native protocol. Named variants
/// use `{tag, atom_keyed_record}`. Browser events select the variant by event
/// name and read only its declared string-keyed payload fields. Rename a tag
/// with `#[live_event(rename = "...")]`; tags must be unique. When combining
/// this with native codec derives, use the same rename in both protocols.
#[proc_macro_derive(LiveEvent, attributes(live_event))]
pub fn event(input: TokenStream) -> TokenStream {
    derive_event(parse_macro_input!(input as DeriveInput))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
fn derive_event(input: DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let name = input.ident;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            name,
            "LiveEvent does not support generic enums",
        ));
    }
    let Data::Enum(data) = input.data else {
        return Err(syn::Error::new_spanned(name, "LiveEvent requires an enum"));
    };
    let mut browser_arms = Vec::new();
    let mut read_arms = Vec::new();
    let mut write_arms = Vec::new();
    let mut tags = std::collections::HashSet::new();
    for variant in data.variants {
        let ident = variant.ident;
        let mut key = ident.unraw().to_string().to_snake_case();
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
        if key.chars().count() > 255 {
            return Err(syn::Error::new_spanned(
                &ident,
                "LiveEvent tags must fit BEAM's 255-character atom limit",
            ));
        }
        if key.is_empty() || !tags.insert(key.clone()) {
            return Err(syn::Error::new_spanned(
                ident,
                "LiveEvent tags must be nonempty and unique",
            ));
        }
        match variant.fields {
            Fields::Unit => {
                browser_arms.push(quote!(#key => Ok(Self::#ident)));
                read_arms.push(quote!(#key => { ::dreamvm_liveview::enum_unit(&value, budget)?; Ok(Self::#ident) }));
                write_arms.push(quote!(Self::#ident => { budget.nodes(1)?; budget.bytes(#key.len())?; Ok(::dreamvm_liveview::Value::Atom(#key)) }));
            }
            Fields::Named(fields) => {
                validate_record_keys(&fields)?;
                let fields = fields
                    .named
                    .iter()
                    .map(|field| field.ident.as_ref().unwrap())
                    .collect::<Vec<_>>();
                let keys = fields
                    .iter()
                    .map(|field| field.unraw().to_string().to_snake_case())
                    .collect::<Vec<_>>();
                browser_arms.push(quote!(#key => {
                    payload.ensure_map()?;
                    budget.nested(|| Ok(Self::#ident { #(#fields: payload.get(#keys, budget)?),* }))
                }));
                read_arms.push(quote!(#key => { ::dreamvm_liveview::enum_record(&value, budget)?; budget.nested(|| budget.nested(|| Ok(Self::#ident { #(#fields: ::dreamvm_liveview::enum_field(&value, #keys, budget)?),* }))) }));
                write_arms.push(quote!(Self::#ident { #(#fields),* } => budget.nested(|| {
                    budget.nodes(1)?;
                    budget.bytes(#key.len())?;
                    let record = budget.nested(|| {
                        Ok(::dreamvm_liveview::Value::Record(vec![#(::dreamvm_liveview::write_named_field(#keys, #fields, budget)?),*]))
                    })?;
                    Ok(::dreamvm_liveview::Value::Tuple(vec![::dreamvm_liveview::Value::Atom(#key), record]))
                })));
            }
            Fields::Unnamed(_) => {
                return Err(syn::Error::new_spanned(
                    ident,
                    "event variants require unit or named fields",
                ));
            }
        }
    }
    let write = if write_arms.is_empty() {
        quote!(match *self {})
    } else {
        quote!(match self { #(#write_arms,)* })
    };
    Ok(quote! {
        impl ::dreamvm_liveview::LiveEvent for #name {
            fn decode(name: &str, payload: ::dreamvm_liveview::Payload<'_>, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<Self, ::dreamvm_liveview::ViewError> {
                let _ = (&payload, &budget);
                match name { #(#browser_arms,)* _ => Err(::dreamvm_liveview::ViewError::UnknownEvent) }
            }
        }
        impl ::dreamvm_liveview::Field for #name {
            fn read(value: ::dreamvm_liveview::MapValueRef<'_>, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<Self, ::dreamvm_liveview::ViewError> {
                match ::dreamvm_liveview::enum_tag(&value, budget)?.as_str() {
                    #(#read_arms,)*
                    _ => Err(::dreamvm_liveview::ViewError::UnknownEvent),
                }
            }
            fn write(&self, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<::dreamvm_liveview::Value, ::dreamvm_liveview::ViewError> {
                let _ = budget;
                #write
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(source: &str) -> ParsedTemplate<'_> {
        tokenize(source).unwrap()
    }

    #[test]
    fn text_attributes_structural_slots_and_svg_have_distinct_contexts() {
        let template = parsed(
            r#"<main><a href={@route} class={@class}>{@title}</a><button disabled={@busy}>Go</button>{@detail}<svg viewBox={@bounds}><title>{@tip}</title><g transform={@position}><rect x={@x} rx={@radius}/></g></svg>{@rows}</main>"#,
        );
        assert!(!template.root);
        assert_eq!(
            template
                .slots
                .iter()
                .map(|slot| slot.context)
                .collect::<Vec<_>>(),
            [
                Context::Route,
                Context::AttributeText,
                Context::Text,
                Context::Boolean,
                Context::Text,
                Context::ViewBox,
                Context::TextOnly,
                Context::Translate,
                Context::Number,
                Context::Number,
                Context::Text
            ]
        );
        assert_eq!(template.statics[0], "<main><a");
        assert_eq!(template.statics.len(), template.slots.len() + 1);
        assert_eq!(template.slots[0].attribute, "href");
    }

    #[test]
    fn svg_fragment_context_applies_to_every_root_and_slot() {
        let parsed = tokenize_in(
            "<g>{@child}<title>{@tip}</title><desc>{@description}</desc></g><line x1={@x}/>{@rows}",
            true,
        )
        .unwrap();
        assert_eq!(
            parsed
                .slots
                .iter()
                .map(|slot| slot.context)
                .collect::<Vec<_>>(),
            [
                Context::Svg,
                Context::TextOnly,
                Context::TextOnly,
                Context::Number,
                Context::Svg
            ]
        );
        assert!(tokenize_in("{@child}", true).is_ok());
        assert!(tokenize_in("<a href={@route}><circle r={@radius}/></a>", true).is_ok());
        for source in ["<g></g>", "<line/>", "<a><circle/></a>"] {
            assert!(tokenize(source).is_err(), "HTML accepted {source}");
        }
        for source in [
            "<div></div>",
            "<g><p>HTML</p></g>",
            "<foreignObject/>",
            "<title><g/></title>",
            "<desc><a>child</a></desc>",
            "<script/>",
            "<style/>",
        ] {
            assert!(tokenize_in(source, true).is_err(), "SVG accepted {source}");
        }
    }

    #[test]
    fn self_closing_html_cannot_hide_browser_raw_text_context() {
        for text in [
            "<script/>{@payload}<!--</script>-->",
            "<style/>{@payload}<!--</style>-->",
            "<div/>{@payload}",
            "<script><!--<script>\n//</script>\n{@payload}\n<!--</script>-->",
            "<svg><p><script/>{@payload}<!--</script>--></p></svg>",
        ] {
            assert!(tokenize(text).is_err(), "accepted {text}");
        }
        assert!(tokenize("<svg><circle/></svg>").is_ok());
        assert!(tokenize("<br/>").is_ok());
    }

    #[test]
    fn raw_text_and_comments_do_not_reject_unrelated_text_slots() {
        assert_eq!(
            parsed(
                "<!-- static {literal} --><div>{@label}</div><textarea>static braces {x}</textarea>"
            )
            .slots
            .len(),
            1
        );
        assert_eq!(parsed("<div title=\">\">{@label}</div>").slots.len(), 1);
        assert_eq!(
            parsed("<svg><title>{@tip}</title><text>{@label}</text></svg>")
                .slots
                .len(),
            2
        );
    }

    #[test]
    fn refuses_executable_untyped_partial_or_malformed_contexts() {
        for source in [
            "<div class=\"{@label}\">value</div>",
            "<div class=prefix{@label}>value</div>",
            "<div title=\">\" class=\"{@label}\">value</div>",
            "<script>{@label}</script>",
            "<svg><script>{@label}</script></svg>",
            "<style>{@label}</style>",
            "<title>{@label}</title>",
            "<textarea>{@label}</textarea>",
            "<!-- {@label} -->",
            "<div style={@css}></div>",
            "<div onclick={@handler}></div>",
            "<iframe srcdoc={@body}></iframe>",
            "<img src={@url}>",
            "<svg><rect fill={@paint}/></svg>",
            "<svg><path d={@path}/></svg>",
            "<svg><g transform=\"translate({@x} 0)\"></g></svg>",
            "<button phx-click={@event}>Go</button>",
            "<div {@attributes}></div>",
            "<{@element}></{@element}>",
            "<div>{some_expression}</div>",
            "<div>{@field + 1}</div>",
            "<div>{@field</div>",
            "<div>}</div>",
            "<div><span></div>",
            "<div>",
        ] {
            assert!(tokenize(source).is_err(), "accepted {source}");
        }
    }

    #[test]
    fn stateless_templates_keep_conservative_fragment_root_metadata() {
        for source in [
            "<div>{@value}</div>",
            "\n<svg><title>Tip</title></svg>\n",
            "<input checked={@checked}>",
        ] {
            assert!(!parsed(source).root, "{source}");
        }
        for source in [
            "",
            "<div></div><div></div>",
            "{@child}",
            "text<div></div>",
            "<!-- note --><div></div>",
        ] {
            assert!(!parsed(source).root, "{source}");
        }
    }

    #[test]
    fn attribute_slot_owns_all_presence_markup_and_whitespace() {
        let template =
            parsed("<input\n  disabled={@busy} checked={@checked} aria-checked={@checked}>");
        assert_eq!(template.statics, ["<input", "", "", ">"]);
        assert_eq!(template.slots[0].attribute, "disabled");
        assert_eq!(template.slots[1].context, Context::Boolean);
        assert_eq!(template.slots[2].context, Context::AttributeText);
    }

    #[test]
    fn derives_reject_ambiguous_or_unsupported_schemas() {
        assert!(
            derive_event(syn::parse_quote!(
                enum Event {
                    A,
                    #[live_event(rename = "a")]
                    B,
                }
            ))
            .is_err()
        );
        assert!(
            derive_event(syn::parse_quote!(
                enum Event {
                    Tuple(i64),
                }
            ))
            .is_err()
        );
        assert!(
            derive_assigns(syn::parse_quote!(
                struct Assigns<T> {
                    field: T,
                }
            ))
            .is_err()
        );
    }

    #[test]
    fn emitted_code_has_shared_budget_and_both_slot_paths() {
        let code = compile_template(TemplateInput {
            assigns: syn::parse_quote!(Assigns),
            source: LitStr::new(
                "<p title={@title}>{@count}</p>",
                proc_macro2::Span::call_site(),
            ),
        })
        .unwrap()
        .to_string();
        assert!(code.contains("project_slot"));
        assert!(code.contains("attribute_text"));
        assert!(code.contains("render_content"));
        assert!(code.contains("root : false"));
        let assigns = derive_assigns(syn::parse_quote!(
            struct A {
                count: i64,
            }
        ))
        .unwrap()
        .to_string();
        assert!(assigns.contains("read_named_field"));
        assert!(assigns.contains("payload . assign"));
        assert!(assigns.contains("write_named_field"));
        assert!(assigns.contains("budget . nested"));
    }
    #[test]
    fn unicode_and_static_boolean_attributes_preserve_source_boundaries() {
        let template = parsed(
            "<main hidden aria-label=\"é\"><p>日本語 {@label} λ</p><input required disabled={@busy}></main>",
        );
        assert!(!template.root);
        assert_eq!(template.slots.len(), 2);
        assert_eq!(
            template.statics[0],
            "<main hidden aria-label=\"é\"><p>日本語 "
        );
        assert_eq!(template.statics[1], " λ</p><input required");
        assert_eq!(parsed("<div title=\"\">{@label}</div>").slots.len(), 1);
        assert!(tokenize("<div title=>body</div>").is_err());
    }

    #[test]
    fn raw_text_literal_braces_and_svg_namespace_transitions_are_explicit() {
        assert_eq!(
            parsed("<main><!-- {literal} --><textarea>{static}</textarea>{@label}</main>")
                .slots
                .len(),
            1
        );
        for source in [
            "<script>const o = {x: 1};</script>",
            "<style>p { color: red; }</style>",
            "<svg><foreignObject><div>{@label}</div></foreignObject></svg>",
            "<svg><title><div>{@label}</div></title></svg>",
            "<math><mtext>{@label}</mtext></math>",
            "<noscript>{@label}</noscript>",
            "<select><title><option onclick=\"</title>{@payload}\">x</option></select>",
            "<![CDATA[hidden]]><div>{@payload}</div>",
            "<frameset><textarea>{@payload}</textarea></frameset>",
            "<!--><button onclick=\"-->{@payload}\">x</button>",
            "<!-- hidden --!><button onclick=\"-->{@payload}\">x</button>",
        ] {
            assert!(tokenize(source).is_err(), "accepted {source}");
        }
        assert_eq!(
            parsed("<svg><title>{@tip}</title><text>{@label}</text></svg>")
                .slots
                .len(),
            2
        );
    }
}
