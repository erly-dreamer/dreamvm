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
/// In ordinary text `{` starts a slot and a bare `}` is rejected; literal
/// braces are accepted only in `<!-- text -->` comments and raw-text element
/// bodies (`textarea`), or spelled with character references (`&#123;`,
/// `&#125;`) in ordinary text.
/// Unknown fields and incompatible field types fail ordinary Rust type checking.
/// Script/style and legacy raw-text elements are rejected even when static; load
/// assets in the application layout. SVG uses an explicit geometry/text element
/// set; title/desc support text only and foreignObject is unsupported.
/// A stream row declares `id={@stream_dom_id}` on its single root element.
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
    Href,
    Number,
    ViewBox,
    Translate,
    Path,
}
impl Context {
    fn content_helper(self) -> Option<proc_macro2::Ident> {
        match self {
            Self::Text | Self::Svg | Self::TextOnly => Some(syn::Ident::new(
                "render_content",
                proc_macro2::Span::call_site(),
            )),
            _ => None,
        }
    }

    fn presence_kind(self) -> Option<proc_macro2::Ident> {
        let name = match self {
            Self::AttributeText => "Text",
            Self::Boolean => "Boolean",
            Self::Route => "Route",
            Self::Href => "HrefKind",
            Self::Number => "Number",
            Self::ViewBox => "ViewBoxKind",
            Self::Translate => "TranslateKind",
            Self::Path => "SvgPathKind",
            _ => return None,
        };
        Some(syn::Ident::new(name, proc_macro2::Span::call_site()))
    }
}
struct TemplateSlot {
    start: usize,
    end: usize,
    field: syn::Ident,
    context: Context,
    attribute: String,
    in_stream_container: bool,
}
struct ParsedTemplate<'a> {
    statics: Vec<&'a str>,
    slots: Vec<TemplateSlot>,
    root: bool,
    stream_id_slot: Option<usize>,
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
    let stream_id_slot = match parsed.stream_id_slot {
        Some(index) => quote!(Some(#index)),
        None => quote!(None),
    };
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
    if let Some(index) = parsed.stream_id_slot {
        hash(b"stream_dom_id");
        hash(&(index as u64).to_le_bytes());
    }
    let slots = parsed
        .slots
        .iter()
        .map(|slot| {
            let field = &slot.field;
            let key = field.unraw().to_string().to_snake_case();
            let attribute = &slot.attribute;
            hash(format!("{:?}:{}", slot.context, attribute).as_bytes());
            let (render, stream) = if let Some(helper) = slot.context.content_helper() {
                let context = match slot.context {
                    Context::Text => quote!(Html),
                    Context::Svg => quote!(Svg),
                    Context::TextOnly => quote!(TextOnly),
                    _ => unreachable!(),
                };
                (
                    quote!(::dreamvm_liveview::__private::#helper(
                        value, ::dreamvm_liveview::__private::ContentContext::#context, budget,
                    )),
                    quote!(const {
                        ::dreamvm_liveview::__private::stream_slot(
                            |assigns: &#assigns| &assigns.#field,
                            ::dreamvm_liveview::__private::ContentContext::#context,
                        )
                    }),
                )
            } else {
                let kind = slot.context.presence_kind().expect("attribute context");
                (
                    quote!(
                        <_ as ::dreamvm_liveview::__private::presence::Present<
                            ::dreamvm_liveview::__private::presence::#kind
                        >>::present(value, #attribute, budget)
                    ),
                    quote!(::core::option::Option::None),
                )
            };
            let in_stream_container = slot.in_stream_container;
            quote! {
                ::dreamvm_liveview::__private::Slot {
                    field: #key,
                    stream: #stream,
                    in_stream_container: #in_stream_container,
                    render: |assigns: &#assigns, budget| {
                        let value = &assigns.#field;
                        #render
                    },
                    project: |payload, budget| ::dreamvm_liveview::__private::project_slot::<#assigns, _>(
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

        const {
            &::dreamvm_liveview::Template::<#assigns>::__new(
                ::dreamvm_liveview::__private::ContentContext::#context,
                &[#(#statics),*],
                #fingerprint,
                #root,
                #stream_id_slot,
                &[#(#slots),*],
            )
        }
    }})
}

#[derive(Debug)]
struct Element {
    name: String,
    svg: bool,
    raw_text: bool,
    has_id: bool,
    has_phx_update_stream: bool,
    _start_pos: usize,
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
/// Raw-text bodies read literally. Runs after the opening-element grammar has
/// admitted the element, and that grammar admits only static non-SVG
/// `textarea` here: script/style and the legacy raw-text elements are
/// rejected outright, and non-SVG title/noscript/math are outside the
/// admitted HTML element set.
fn raw_text(name: &str, svg: bool) -> bool {
    !svg && name == "textarea"
}
fn parse_slot(
    text: &str,
    start: usize,
    context: Context,
    attribute: String,
    slot_start: usize,
    in_stream_container: bool,
) -> Result<TemplateSlot, String> {
    let at = || format!(" at {}", position(text, start));
    let end = text[start..]
        .find('}')
        .ok_or_else(|| format!("unclosed template slot{}", at()))?
        + start;
    let expression = text[start + 1..end].trim();
    let field = expression.strip_prefix('@').ok_or_else(|| {
        format!(
            "only {{@field}} slots are supported; use typed components for conditional content{}",
            at()
        )
    })?;
    let field = syn::parse_str::<syn::Ident>(field).map_err(|_| {
        format!(
            "expected one assigns field after @; template expressions are unsupported{}",
            at()
        )
    })?;
    Ok(TemplateSlot {
        start: slot_start,
        end: end + 1,
        field,
        context,
        attribute,
        in_stream_container,
    })
}
fn whatwg_numeric_replacement(cp: u32) -> char {
    match cp {
        0x00 | 0xD800..=0xDFFF => '\u{FFFD}',
        c if c > 0x10FFFF => '\u{FFFD}',
        0x80 => '\u{20AC}',
        0x82 => '\u{201A}',
        0x83 => '\u{0192}',
        0x84 => '\u{201E}',
        0x85 => '\u{2026}',
        0x86 => '\u{2020}',
        0x87 => '\u{2021}',
        0x88 => '\u{02C6}',
        0x89 => '\u{2030}',
        0x8A => '\u{0160}',
        0x8B => '\u{2039}',
        0x8C => '\u{0152}',
        0x8E => '\u{017D}',
        0x91 => '\u{2018}',
        0x92 => '\u{2019}',
        0x93 => '\u{201C}',
        0x94 => '\u{201D}',
        0x95 => '\u{2022}',
        0x96 => '\u{2013}',
        0x97 => '\u{2014}',
        0x98 => '\u{02DC}',
        0x99 => '\u{2122}',
        0x9A => '\u{0161}',
        0x9B => '\u{203A}',
        0x9C => '\u{0153}',
        0x9E => '\u{017E}',
        0x9F => '\u{0178}',
        _ => char::from_u32(cp).unwrap_or('\u{FFFD}'),
    }
}

fn decode_named_entity(name: &str) -> Option<&'static str> {
    match name {
        "amp" => Some("&"),
        "lt" => Some("<"),
        "gt" => Some(">"),
        "quot" => Some("\""),
        "apos" => Some("'"),
        "sol" => Some("/"),
        "bsol" => Some("\\"),
        "Tab" => Some("\t"),
        "NewLine" => Some("\n"),
        "colon" => Some(":"),
        "nbsp" => Some("\u{00A0}"),
        "num" => Some("#"),
        "quest" => Some("?"),
        "percnt" => Some("%"),
        "lpar" => Some("("),
        "rpar" => Some(")"),
        "period" => Some("."),
        "comma" => Some(","),
        "semi" => Some(";"),
        "copy" | "COPY" => Some("\u{00A9}"),
        "reg" | "REG" => Some("\u{00AE}"),
        "mdash" => Some("\u{2014}"),
        "ndash" => Some("\u{2013}"),
        "laquo" => Some("\u{00AB}"),
        "raquo" => Some("\u{00BB}"),
        "hellip" => Some("\u{2026}"),
        "trade" => Some("\u{2122}"),
        _ => None,
    }
}

fn is_legacy_entity(name: &str) -> bool {
    matches!(
        name,
        "amp" | "lt" | "gt" | "quot" | "nbsp" | "copy" | "reg" | "COPY" | "REG"
    )
}

fn decode_html_entities(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'&' {
            let ch_start = i;
            i += 1;
            while i < bytes.len() && bytes[i] & 0xC0 == 0x80 {
                i += 1;
            }
            out.push_str(&raw[ch_start..i]);
            continue;
        }
        let amp_pos = i;
        i += 1;
        if i >= bytes.len() {
            out.push('&');
            continue;
        }
        if bytes[i] == b'#' {
            i += 1;
            let hex = i < bytes.len() && (bytes[i] == b'x' || bytes[i] == b'X');
            if hex {
                i += 1;
            }
            let digit_start = i;
            let mut value: u32 = 0;
            let mut saturated = false;
            if hex {
                while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                    if !saturated {
                        value = value
                            .checked_mul(16)
                            .and_then(|v| {
                                let d = match bytes[i] {
                                    b'0'..=b'9' => bytes[i] - b'0',
                                    b'a'..=b'f' => bytes[i] - b'a' + 10,
                                    b'A'..=b'F' => bytes[i] - b'A' + 10,
                                    _ => unreachable!(),
                                };
                                v.checked_add(d as u32)
                            })
                            .unwrap_or_else(|| {
                                saturated = true;
                                u32::MAX
                            });
                    }
                    i += 1;
                }
            } else {
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    if !saturated {
                        value = value
                            .checked_mul(10)
                            .and_then(|v| v.checked_add((bytes[i] - b'0') as u32))
                            .unwrap_or_else(|| {
                                saturated = true;
                                u32::MAX
                            });
                    }
                    i += 1;
                }
            }
            if i > digit_start {
                if i < bytes.len() && bytes[i] == b';' {
                    i += 1;
                }
                if saturated {
                    out.push('\u{FFFD}');
                } else {
                    out.push(whatwg_numeric_replacement(value));
                }
                continue;
            }
            out.push_str(&raw[amp_pos..i]);
            continue;
        }
        let name_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphanumeric() {
            i += 1;
            if i - name_start > 32 {
                break;
            }
        }
        let name = &raw[name_start..i];
        let terminated = i < bytes.len() && bytes[i] == b';';
        if terminated {
            i += 1;
        }
        if let Some(replacement) = decode_named_entity(name) {
            let should_decode = if terminated {
                true
            } else if !is_legacy_entity(name) {
                false
            } else {
                let next = bytes.get(i).copied();
                !matches!(
                    next,
                    Some(b'=') | Some(b'0'..=b'9') | Some(b'A'..=b'Z') | Some(b'a'..=b'z')
                )
            };
            if should_decode {
                out.push_str(replacement);
            } else {
                out.push('&');
                out.push_str(name);
            }
        } else {
            out.push('&');
            out.push_str(name);
            if terminated {
                out.push(';');
            }
        }
    }
    out
}

const MAX_URL_BYTES: usize = 65_536;

fn validate_static_url(
    raw_value: &str,
    attr: &str,
    text: &str,
    offset: usize,
) -> Result<(), String> {
    let decoded = decode_html_entities(raw_value);
    if decoded.len() > MAX_URL_BYTES {
        return Err(format!(
            "static {attr}=... exceeds {MAX_URL_BYTES}-byte limit ({} bytes) at {}",
            decoded.len(),
            position(text, offset)
        ));
    }
    let result = if attr == "action" {
        validate_static_route(&decoded)
    } else {
        validate_static_href(&decoded)
    };
    result.map_err(|reason| {
        format!(
            "static {attr}={raw_value:?} is invalid: {reason} at {}",
            position(text, offset)
        )
    })
}

fn validate_static_route(decoded: &str) -> Result<(), String> {
    if !decoded.starts_with('/') {
        return Err("action must be a rooted internal path starting with '/'".into());
    }
    if decoded.starts_with("//") {
        return Err("protocol-relative URLs are not permitted".into());
    }
    validate_static_encoded(decoded.as_bytes(), true)
}

fn validate_static_href(decoded: &str) -> Result<(), String> {
    if decoded.starts_with('/') {
        return validate_static_route(decoded);
    }
    if decoded.starts_with('#') || decoded.starts_with('?') {
        return validate_static_encoded(decoded.as_bytes(), false);
    }
    if decoded.starts_with("//") {
        return Err("protocol-relative URLs are not permitted; use https://".into());
    }
    let rest = if decoded.len() >= 8 && decoded.as_bytes()[..8].eq_ignore_ascii_case(b"https://") {
        Some(&decoded[8..])
    } else if decoded.len() >= 7 && decoded.as_bytes()[..7].eq_ignore_ascii_case(b"http://") {
        Some(&decoded[7..])
    } else {
        None
    };
    let Some(rest) = rest else {
        let scheme_end = decoded.find(':').unwrap_or(decoded.len());
        let scheme = &decoded[..scheme_end];
        return Err(format!(
            "scheme {scheme:?} is not permitted; only http:// and https:// are accepted"
        ));
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if !validate_static_authority(authority) {
        return Err(format!("invalid authority {authority:?}"));
    }
    validate_static_encoded(decoded.as_bytes(), false)
}

fn validate_static_authority(authority: &str) -> bool {
    let (host_ok, port) = if let Some(bracketed) = authority.strip_prefix('[') {
        match bracketed.split_once(']') {
            Some((ip, port)) => (ip.parse::<std::net::Ipv6Addr>().is_ok(), port),
            None => return false,
        }
    } else {
        let end = authority.find(':').unwrap_or(authority.len());
        let host = &authority[..end];
        let host_ok = !host.is_empty()
            && !host.contains(['@', '%', '[', ']'])
            && validate_static_hostname(host);
        (host_ok, &authority[end..])
    };
    host_ok
        && (port.is_empty()
            || port.strip_prefix(':').is_some_and(|digits| {
                !digits.is_empty()
                    && digits.bytes().all(|b| b.is_ascii_digit())
                    && digits.parse::<u16>().is_ok()
            }))
}

fn validate_static_hostname(host: &str) -> bool {
    if host.is_empty() {
        return false;
    }
    if host.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return host.parse::<std::net::Ipv4Addr>().is_ok();
    }
    for label in host.split('.') {
        if label.is_empty()
            || label.starts_with('-')
            || label.ends_with('-')
            || !label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return false;
        }
    }
    true
}

fn validate_static_encoded(bytes: &[u8], local_path: bool) -> Result<(), String> {
    if bytes.iter().any(|b| b.is_ascii_control() || *b == b'\\') {
        return Err("contains control characters or backslashes".into());
    }
    for ch in std::str::from_utf8(bytes).unwrap_or("").chars() {
        if ch.is_whitespace() || ch.is_control() {
            return Err(format!("contains prohibited character U+{:04X}", ch as u32));
        }
    }
    let mut i = 0;
    let mut in_path = local_path;
    while i < bytes.len() {
        if matches!(bytes[i], b'?' | b'#') {
            in_path = false;
        }
        if bytes[i] == b'%' {
            let hex = bytes
                .get(i + 1..i + 3)
                .ok_or_else(|| "malformed percent escape".to_owned())?;
            let hi = hex_val(hex[0]).ok_or_else(|| "malformed percent escape".to_owned())?;
            let lo = hex_val(hex[1]).ok_or_else(|| "malformed percent escape".to_owned())?;
            let value = hi * 16 + lo;
            if value <= 0x1F || value == 0x7F {
                return Err(format!("percent-encoded control character %{:02X}", value));
            }
            if in_path && matches!(value, b'\\' | b'/') {
                return Err("encoded path separator in path segment".into());
            }
            i += 2;
        }
        i += 1;
    }
    Ok(())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn attribute_context(element: &str, name: &str, svg: bool) -> Result<Context, String> {
    let lower = name.to_ascii_lowercase();
    if matches!(lower.as_str(), "id" | "class" | "title" | "name" | "value")
        || lower.starts_with("aria-")
        || lower.starts_with("data-")
        || lower.starts_with("phx-value-")
    {
        return Ok(Context::AttributeText);
    }
    if !svg && lower == "datetime" {
        if element == "time" {
            return Ok(Context::AttributeText);
        }
        return Err(format!(
            "dynamic datetime is only supported on <time> elements, not <{element}>"
        ));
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
    if lower == "href" {
        return Ok(Context::Href);
    }
    if lower == "action" {
        return Ok(Context::Route);
    }
    if svg {
        return match name {
            "x" | "y" | "x1" | "y1" | "x2" | "y2" | "width" | "height" | "cx" | "cy" | "r"
            | "rx" | "ry" => Ok(Context::Number),
            "viewBox" => Ok(Context::ViewBox),
            "transform" => Ok(Context::Translate),
            "d" if element == "path" => Ok(Context::Path),
            _ => Err(format!(
                "dynamic SVG attribute {name:?} is unsupported; use a reviewed typed geometry context or static palette classes"
            )),
        };
    }
    Err(format!(
        "dynamic attribute {name:?} is unsupported; executable contexts, arbitrary URLs and event names are not accepted"
    ))
}

/// Renders a scanner byte offset as a user-facing position inside the template
/// string. Errors span the whole Rust literal (a proc-macro span cannot point
/// into its interior), so this carried position is the precise locator.
fn position(text: &str, offset: usize) -> String {
    let prefix = &text[..offset];
    let line = prefix.matches('\n').count() + 1;
    let column = prefix
        .rfind('\n')
        .map_or(prefix, |newline| &prefix[newline + 1..])
        .chars()
        .count()
        + 1;
    format!("line {line}, column {column}")
}

fn find_raw_text_close(haystack: &[u8], name_lower: &[u8]) -> Option<usize> {
    let close_len = 2 + name_lower.len();
    let mut pos = 0;
    while pos + close_len <= haystack.len() {
        let rel = haystack[pos..].iter().position(|&b| b == b'<')?;
        let start = pos + rel;
        if start + close_len > haystack.len() {
            return None;
        }
        if haystack[start + 1] == b'/'
            && haystack[start + 2..start + close_len].eq_ignore_ascii_case(name_lower)
            && matches!(
                haystack.get(start + close_len),
                Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/')
            )
        {
            return Some(start);
        }
        pos = start + 1;
    }
    None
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
    let mut stream_id_slot = None;
    let mut direct_elements = 0;
    let mut direct_content = false;
    while index < bytes.len() {
        if let Some(element) = stack.last().filter(|element| element.raw_text) {
            let end =
                find_raw_text_close(&bytes[index..], element.name.as_bytes()).ok_or_else(|| {
                    format!(
                        "unclosed raw-text element {} at {}",
                        element.name,
                        position(text, index)
                    )
                })? + index;
            if let Some(slot_pos) = text[index..end].find("{@").map(|off| index + off) {
                return Err(format!(
                    "dynamic slots in {} content are unsupported at {}",
                    element.name,
                    position(text, slot_pos)
                ));
            }
            index = end;
        }
        if text[index..].starts_with("<!--") {
            let end = text[index + 4..]
                .find("-->")
                .ok_or_else(|| format!("unclosed HTML comment at {}", position(text, index)))?
                + index
                + 7;
            let body = &text[index + 4..end - 3];
            if body.starts_with(['>', '-']) || body.contains("--") {
                return Err(format!(
                    "HTML comments must use the well-formed <!-- text --> subset at {}",
                    position(text, index)
                ));
            }
            if let Some(slot_pos) = body.find("{@").map(|off| index + 4 + off) {
                return Err(format!(
                    "dynamic slots in HTML comments are unsupported at {}",
                    position(text, slot_pos)
                ));
            }
            index = end;
            continue;
        }
        if bytes[index] == b'<' {
            let element_start = index;
            if text[index..].starts_with("<!") || text[index..].starts_with("<?") {
                return Err(format!(
                    "markup declarations and processing instructions belong in the application layout at {}",
                    position(text, element_start)
                ));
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
                return Err(format!(
                    "expected a static HTML/SVG element name at {}",
                    position(text, element_start)
                ));
            }
            let name = text[name_start..index].to_ascii_lowercase();
            if matches!(
                name.as_str(),
                "script" | "style" | "xmp" | "iframe" | "noembed" | "noframes" | "plaintext"
            ) {
                return Err(format!(
                    "element {name:?} is unsupported in Rust component templates; load assets in the application layout at {}",
                    position(text, element_start)
                ));
            }
            if closing {
                while bytes.get(index).is_some_and(u8::is_ascii_whitespace) {
                    index += 1;
                }
                if bytes.get(index) != Some(&b'>') {
                    return Err(format!(
                        "closing tags cannot contain attributes or dynamics at {}",
                        position(text, index)
                    ));
                }
                index += 1;
                let element = stack.pop().ok_or_else(|| {
                    format!(
                        "unexpected closing element {name} at {}",
                        position(text, element_start)
                    )
                })?;
                if element.name != name {
                    return Err(format!(
                        "closing element {name} does not match {} at {}",
                        element.name,
                        position(text, element_start)
                    ));
                }
                continue;
            }
            if stack.is_empty() {
                direct_elements += 1;
            }
            let svg = name == "svg" || stack.last().map_or(outer_svg, |element| element.svg);
            if stack.last().is_some_and(|element| {
                element.svg && matches!(element.name.as_str(), "title" | "desc")
            }) {
                return Err(format!(
                    "SVG title and desc support escaped text only, not child elements at {}",
                    position(text, element_start)
                ));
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
                    "unsupported SVG element {name:?}; foreign-content integration is outside this template subset at {}",
                    position(text, element_start)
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
                    "unsupported HTML component element {name:?}; document and executable contexts belong in the application layout at {}",
                    position(text, element_start)
                ));
            }
            let mut self_closing = false;
            let mut has_id = false;
            let mut seen_id = false;
            let mut has_phx_update_stream = false;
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
                    None => {
                        return Err(format!(
                            "unclosed element {name} at {}",
                            position(text, index)
                        ));
                    }
                    _ => {}
                }
                if index == whitespace_start {
                    return Err(format!(
                        "attributes must be separated by whitespace at {}",
                        position(text, index)
                    ));
                }
                let attribute_start = index;
                while bytes.get(index).is_some_and(|byte| is_name_byte(*byte)) {
                    index += 1;
                }
                if index == attribute_start {
                    return Err(format!(
                        "expected a static attribute name; attribute spreads are unsupported at {}",
                        position(text, index)
                    ));
                }
                let attribute = &text[attribute_start..index];
                let attr_lower = attribute.to_ascii_lowercase();
                if attr_lower == "id" {
                    if seen_id {
                        return Err(format!(
                            "duplicate id attribute at {}",
                            position(text, index)
                        ));
                    }
                    seen_id = true;
                }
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
                        let context = attribute_context(&name, attribute, svg)
                            .map_err(|message| format!("{message} at {}", position(text, index)))?;
                        let slot = parse_slot(
                            text,
                            index,
                            context,
                            attribute.to_owned(),
                            whitespace_start,
                            false,
                        )?;
                        index = slot.end;
                        if attr_lower == "id" && slot.field == "stream_dom_id" {
                            if !stack.is_empty() {
                                return Err(
                                    "the stream DOM ID must be on the row's root element".into()
                                );
                            }
                            stream_id_slot = Some(slots.len());
                        }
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
                            return Err(format!(
                                "unclosed value for attribute {attribute} at {}",
                                position(text, value_start)
                            ));
                        }
                        if let Some(brace_pos) = text[value_start..index]
                            .find(['{', '}'])
                            .map(|off| value_start + off)
                        {
                            return Err(format!(
                                "dynamic attribute {attribute:?} must occupy its complete unquoted value: {attribute}={{@field}} at {}",
                                position(text, brace_pos)
                            ));
                        }
                        if attr_lower == "href" || attr_lower == "action" {
                            let raw_value = &text[value_start..index];
                            validate_static_url(raw_value, &attr_lower, text, value_start)?;
                        }
                        if attr_lower == "phx-update" && &text[value_start..index] == "stream" {
                            has_phx_update_stream = true;
                        }
                        has_id |= attr_lower == "id" && !text[value_start..index].trim().is_empty();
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
                            return Err(format!(
                                "missing value for attribute {attribute} at {}",
                                position(text, attribute_start)
                            ));
                        }
                        if let Some(brace_pos) = text[value_start..index]
                            .find(['{', '}'])
                            .map(|off| value_start + off)
                        {
                            return Err(format!(
                                "dynamic attribute {attribute:?} must occupy its complete value at {}",
                                position(text, brace_pos)
                            ));
                        }
                        if attr_lower == "href" || attr_lower == "action" {
                            let raw_value = &text[value_start..index];
                            validate_static_url(raw_value, &attr_lower, text, value_start)?;
                        }
                        if attr_lower == "phx-update" && &text[value_start..index] == "stream" {
                            has_phx_update_stream = true;
                        }
                        has_id |= attr_lower == "id";
                    }
                    None => {
                        return Err(format!(
                            "missing value for attribute {attribute} at {}",
                            position(text, attribute_start)
                        ));
                    }
                }
            }
            if self_closing && !svg && !is_void(&name) {
                return Err(format!(
                    "self-closing non-void HTML element {name:?} is unsupported at {}",
                    position(text, element_start)
                ));
            }
            if !self_closing && (svg || !is_void(&name)) {
                stack.push(Element {
                    raw_text: raw_text(&name, svg),
                    name,
                    svg,
                    has_id,
                    has_phx_update_stream,
                    _start_pos: element_start,
                });
            }
        } else if bytes[index] == b'{' {
            direct_content |= stack.is_empty();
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
            let in_stream = stack
                .last()
                .is_some_and(|el| el.has_id && el.has_phx_update_stream);
            let slot = parse_slot(text, index, context, String::new(), index, in_stream)?;
            index = slot.end;
            slots.push(slot);
        } else if bytes[index] == b'}' {
            return Err(format!(
                "unexpected closing template brace at {}",
                position(text, index)
            ));
        } else {
            // Keep the next scanner position at a UTF-8 boundary. Attribute
            // scans stop at ASCII delimiters, so their slices are also valid.
            let ch = text[index..].chars().next().expect("index is within text");
            direct_content |= stack.is_empty() && !ch.is_whitespace();
            index += ch.len_utf8();
        }
    }
    if let Some(element) = stack.last() {
        return Err(format!(
            "unclosed element {} at end of template",
            element.name
        ));
    }
    let mut statics = Vec::with_capacity(slots.len() + 1);
    let mut previous = 0;
    for slot in &slots {
        statics.push(&text[previous..slot.start]);
        previous = slot.end;
    }
    statics.push(&text[previous..]);
    if let Some(index) = stream_id_slot {
        if direct_elements != 1 || direct_content {
            return Err("a stream row must have a single direct root element".into());
        }
        slots.remove(index);
    }
    Ok(ParsedTemplate {
        statics,
        slots,
        // Lexical balance cannot prove HTML browser tree shape (implicit closing).
        root: false,
        stream_id_slot,
    })
}

/// Decode a named-field assigns record from the socket's atom-keyed map.
///
/// Also implements the bounded `Field` record protocol, so the same struct can
/// be used in a stateless component, optional child or keyed row collection.
/// Generic structs are rejected; declare concrete field types.
#[proc_macro_derive(Assigns)]
pub fn assigns(input: TokenStream) -> TokenStream {
    derive_assigns(parse_macro_input!(input as DeriveInput))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
/// Derives each field's canonical snake-case key, rejecting duplicates and
/// keys over BEAM's 255-character atom limit. The returned keys feed the
/// generated readers and writers, so validation and codegen share one
/// derivation.
fn record_keys(fields: &syn::FieldsNamed) -> syn::Result<Vec<String>> {
    let mut seen = std::collections::HashSet::new();
    let mut keys = Vec::new();
    for field in &fields.named {
        let ident = field.ident.as_ref().expect("named field has an identifier");
        let key = ident.unraw().to_string().to_snake_case();
        if !seen.insert(key.clone()) {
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
        keys.push(key);
    }
    Ok(keys)
}

fn live_stream_row_type(ty: &syn::Type) -> Option<&syn::Type> {
    let syn::Type::Path(type_path) = ty else {
        return None;
    };
    let last = type_path.path.segments.last()?;
    if last.ident != "LiveStream" {
        return None;
    }
    let syn::PathArguments::AngleBracketed(args) = &last.arguments else {
        return None;
    };
    let syn::GenericArgument::Type(row_ty) = args.args.first()? else {
        return None;
    };
    Some(row_ty)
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
    let keys = record_keys(&fields)?;
    for (field, key) in fields.named.iter().zip(keys.iter()) {
        let ident = field.ident.as_ref().expect("named field has an identifier");
        if key == "flash" {
            return Err(syn::Error::new_spanned(
                ident,
                "`:flash` is reserved by Phoenix; use `ctx.put_flash(...)` / `ctx.clear_flash()` instead",
            ));
        }
        if key == "live_action" {
            return Err(syn::Error::new_spanned(
                ident,
                "`:live_action` is reserved by Phoenix; use `ctx.live_action()` instead",
            ));
        }
        if key == "streams" {
            return Err(syn::Error::new_spanned(
                ident,
                "`:streams` is owned by Phoenix LiveView; declare a `LiveStream<Row>` field \
                 named after the stream and queue rows with `ViewReady::stream` or \
                 `ViewEffects::stream`",
            ));
        }
    }
    let mut stream_keys = Vec::new();
    for (field, key) in fields.named.iter().zip(keys.iter()) {
        if let Some(row_ty) = live_stream_row_type(&field.ty) {
            let ident = field.ident.as_ref().unwrap();
            let const_name =
                syn::Ident::new(&ident.unraw().to_string().to_uppercase(), ident.span());
            stream_keys.push(quote! {
                pub const #const_name: ::dreamvm_liveview::StreamKey<#row_ty> =
                    ::dreamvm_liveview::StreamKey::new(#key);
            });
        }
    }
    let fields = fields
        .named
        .iter()
        .map(|field| field.ident.as_ref().unwrap())
        .collect::<Vec<_>>();
    Ok(quote! {
        impl #name {
            #(#stream_keys)*
        }
        impl ::dreamvm_liveview::Assigns for #name {
            fn decode(payload: ::dreamvm_liveview::Payload<'_>, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<Self, ::dreamvm_liveview::ViewError> {
                payload.ensure_map()?;
                budget.nested(|| {
                    Ok(Self { #(#fields: payload.assign_with_budget(#keys, budget)?),* })
                })
            }
            fn fields(&self, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<Vec<(&'static str, ::dreamvm_liveview::Value)>, ::dreamvm_liveview::ViewError> {
                budget.nested(|| {
                    Ok(vec![#(::dreamvm_liveview::__private::write_named_field(#keys, &self.#fields, budget)?),*])
                })
            }
        }
        impl ::dreamvm_liveview::Field for #name {
            fn read(value: ::dreamvm_liveview::MapValueRef<'_>, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<Self, ::dreamvm_liveview::ViewError> {
                if !value.is_map().map_err(|_| ::dreamvm_liveview::ViewError::ProjectionRefused)? {
                    return Err(::dreamvm_liveview::ViewError::InvalidField);
                }
                budget.nested(|| {
                    Ok(Self { #(#fields: ::dreamvm_liveview::__private::read_named_field(&value, #keys, budget)?),* })
                })
            }
            fn write(&self, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<::dreamvm_liveview::Value, ::dreamvm_liveview::ViewError> {
                Ok(::dreamvm_liveview::Value::Record(<Self as ::dreamvm_liveview::Assigns>::fields(self, budget)?))
            }
        }
    })
}

/// Derive the bounded `Field` codec for server `Info` messages or nested
/// records without implementing browser `LiveEvent` dispatch.
///
/// Supports named-field structs (encoded as atom-keyed maps) and enums with
/// unit or named-field variants (encoded as snake-case atoms or
/// `{tag, atom_keyed_record}`). Rename an enum variant tag with
/// `#[field(rename = "...")]`.
#[proc_macro_derive(Field, attributes(field))]
pub fn field_derive(input: TokenStream) -> TokenStream {
    derive_field(parse_macro_input!(input as DeriveInput))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}

fn derive_field(input: DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    for attr in &input.attrs {
        if attr.path().is_ident("field") {
            return Err(syn::Error::new_spanned(
                attr,
                "field options belong on variants, not on the type",
            ));
        }
    }
    let name = input.ident;
    if !input.generics.params.is_empty() {
        return Err(syn::Error::new_spanned(
            name,
            "Field does not support generic types",
        ));
    }
    match input.data {
        Data::Struct(data) => {
            let Fields::Named(fields) = data.fields else {
                return Err(syn::Error::new_spanned(
                    name,
                    "Field structs require named fields",
                ));
            };
            for field in &fields.named {
                if field.attrs.iter().any(|attr| attr.path().is_ident("field")) {
                    let ident = field.ident.as_ref().expect("named field has an identifier");
                    return Err(syn::Error::new_spanned(
                        ident,
                        "field options are only supported on enum variants",
                    ));
                }
            }
            let keys = record_keys(&fields)?;
            let fields = fields
                .named
                .iter()
                .map(|field| field.ident.as_ref().unwrap())
                .collect::<Vec<_>>();
            Ok(quote! {
                impl ::dreamvm_liveview::Field for #name {
                    fn read(value: ::dreamvm_liveview::MapValueRef<'_>, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<Self, ::dreamvm_liveview::ViewError> {
                        if !value.is_map().map_err(|_| ::dreamvm_liveview::ViewError::ProjectionRefused)? {
                            return Err(::dreamvm_liveview::ViewError::InvalidField);
                        }
                        budget.nested(|| {
                            Ok(Self { #(#fields: ::dreamvm_liveview::__private::read_named_field(&value, #keys, budget)?),* })
                        })
                    }
                    fn write(&self, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<::dreamvm_liveview::Value, ::dreamvm_liveview::ViewError> {
                        let fields = budget.nested(|| {
                            Ok(vec![#(::dreamvm_liveview::__private::write_named_field(#keys, &self.#fields, budget)?),*])
                        })?;
                        Ok(::dreamvm_liveview::Value::Record(fields))
                    }
                }
            })
        }
        Data::Enum(data) => {
            let (read_arms, write_arms, _) = collect_enum_arms(data, "field", "Field", false)?;
            let write = if write_arms.is_empty() {
                quote!(match *self {})
            } else {
                quote!(match self { #(#write_arms,)* })
            };
            Ok(quote! {
                impl ::dreamvm_liveview::Field for #name {
                    fn read(value: ::dreamvm_liveview::MapValueRef<'_>, budget: &::dreamvm_liveview::ProjectionBudget) -> Result<Self, ::dreamvm_liveview::ViewError> {
                        match ::dreamvm_liveview::__private::enum_tag(&value, budget)?.as_str() {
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
        Data::Union(_) => Err(syn::Error::new_spanned(
            name,
            "Field requires a named-field struct or enum",
        )),
    }
}

type EnumArms = (
    Vec<proc_macro2::TokenStream>,
    Vec<proc_macro2::TokenStream>,
    Vec<proc_macro2::TokenStream>,
);

fn collect_enum_arms(
    data: syn::DataEnum,
    attr_name: &str,
    derive_name: &str,
    with_browser: bool,
) -> syn::Result<EnumArms> {
    let mut browser_arms = Vec::new();
    let mut read_arms = Vec::new();
    let mut write_arms = Vec::new();
    let mut tags = std::collections::HashSet::new();
    for variant in data.variants {
        let ident = variant.ident;
        let mut explicit_rename: Option<String> = None;
        for attr in variant
            .attrs
            .iter()
            .filter(|attr| attr.path().is_ident(attr_name))
        {
            attr.parse_nested_meta(|meta| {
                if meta.path.is_ident("rename") {
                    if explicit_rename.is_some() {
                        return Err(meta.error("duplicate `rename` attribute"));
                    }
                    explicit_rename = Some(meta.value()?.parse::<LitStr>()?.value());
                    Ok(())
                } else {
                    Err(meta.error("expected rename"))
                }
            })?;
        }
        let key = explicit_rename.unwrap_or_else(|| ident.unraw().to_string().to_snake_case());
        if key.chars().count() > 255 {
            return Err(syn::Error::new_spanned(
                &ident,
                format!("{derive_name} tags must fit BEAM's 255-character atom limit"),
            ));
        }
        if key.is_empty() || !tags.insert(key.clone()) {
            return Err(syn::Error::new_spanned(
                ident,
                format!("{derive_name} tags must be nonempty and unique"),
            ));
        }
        match variant.fields {
            Fields::Unit => {
                if with_browser {
                    browser_arms.push(quote!(#key => {
                        payload.ensure_map()?;
                        Ok(Self::#ident)
                    }));
                }
                read_arms.push(quote!(#key => { ::dreamvm_liveview::__private::enum_unit(&value, budget)?; Ok(Self::#ident) }));
                write_arms.push(quote!(Self::#ident => { budget.nodes(1)?; budget.bytes(#key.len())?; Ok(::dreamvm_liveview::Value::Atom(#key)) }));
            }
            Fields::Named(fields) => {
                for field in &fields.named {
                    if field
                        .attrs
                        .iter()
                        .any(|attr| attr.path().is_ident(attr_name))
                    {
                        let ident = field.ident.as_ref().expect("named field has an identifier");
                        return Err(syn::Error::new_spanned(
                            ident,
                            format!("{attr_name} options belong on variants, not on fields"),
                        ));
                    }
                }
                let keys = record_keys(&fields)?;
                let fields = fields
                    .named
                    .iter()
                    .map(|field| field.ident.as_ref().unwrap())
                    .collect::<Vec<_>>();
                if with_browser {
                    browser_arms.push(quote!(#key => {
                        payload.ensure_map()?;
                        budget.nested(|| Ok(Self::#ident { #(#fields: payload.get_with_budget(#keys, budget)?),* }))
                    }));
                }
                read_arms.push(quote!(#key => { ::dreamvm_liveview::__private::enum_record(&value, budget)?; budget.nested(|| budget.nested(|| Ok(Self::#ident { #(#fields: ::dreamvm_liveview::__private::enum_field(&value, #keys, budget)?),* }))) }));
                write_arms.push(quote!(Self::#ident { #(#fields),* } => budget.nested(|| {
                    budget.nodes(1)?;
                    budget.bytes(#key.len())?;
                    let record = budget.nested(|| {
                        Ok(::dreamvm_liveview::Value::Record(vec![#(::dreamvm_liveview::__private::write_named_field(#keys, #fields, budget)?),*]))
                    })?;
                    Ok(::dreamvm_liveview::Value::Tuple(vec![::dreamvm_liveview::Value::Atom(#key), record]))
                })));
            }
            Fields::Unnamed(_) => {
                return Err(syn::Error::new_spanned(
                    ident,
                    format!("{derive_name} variants require unit or named fields"),
                ));
            }
        }
    }
    Ok((read_arms, write_arms, browser_arms))
}

/// Dispatch browser events and decode bounded native notification/continuation enums.
///
/// Unit variants use a snake-case atom on the native protocol. Named variants
/// use `{tag, atom_keyed_record}`. Browser events select the variant by event
/// name, require a map payload for both unit and named variants, and read only
/// declared string-keyed payload fields. Rename a tag with
/// `#[live_event(rename = "...")]`; each variant accepts at most one explicit
/// rename and tags must be unique. When combining this with native codec
/// derives, use the same rename in both protocols.
#[proc_macro_derive(LiveEvent, attributes(live_event))]
pub fn event(input: TokenStream) -> TokenStream {
    derive_event(parse_macro_input!(input as DeriveInput))
        .unwrap_or_else(syn::Error::into_compile_error)
        .into()
}
fn derive_event(input: DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    for attr in &input.attrs {
        if attr.path().is_ident("live_event") {
            return Err(syn::Error::new_spanned(
                attr,
                "live_event options belong on variants, not on the enum",
            ));
        }
    }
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
    let (read_arms, write_arms, browser_arms) =
        collect_enum_arms(data, "live_event", "LiveEvent", true)?;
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
                match ::dreamvm_liveview::__private::enum_tag(&value, budget)?.as_str() {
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
            r#"<main><a href={@route} class={@class}>{@title}</a><button disabled={@busy}>Go</button>{@detail}<svg viewBox={@bounds}><title>{@tip}</title><g transform={@position}><rect x={@x} rx={@radius}/></g><path d={@line}/></svg>{@rows}</main>"#,
        );
        assert!(!template.root);
        assert_eq!(
            template
                .slots
                .iter()
                .map(|slot| slot.context)
                .collect::<Vec<_>>(),
            [
                Context::Href,
                Context::AttributeText,
                Context::Text,
                Context::Boolean,
                Context::Text,
                Context::ViewBox,
                Context::TextOnly,
                Context::Translate,
                Context::Number,
                Context::Number,
                Context::Path,
                Context::Text
            ]
        );
        assert_eq!(template.statics[0], "<main><a");
        assert_eq!(template.statics.len(), template.slots.len() + 1);
        assert_eq!(template.slots[0].attribute, "href");
        // Attribute slots consume their ` name=` region, so adjacent attribute
        // slots leave empty static segments between them.
        assert_eq!(
            template.statics,
            [
                "<main><a",
                "",
                ">",
                "</a><button",
                ">Go</button>",
                "<svg",
                "><title>",
                "</title><g",
                "><rect",
                "",
                "/></g><path",
                "/></svg>",
                "</main>",
            ]
        );
        assert_eq!(
            template
                .slots
                .iter()
                .map(|slot| slot.field.to_string())
                .collect::<Vec<_>>(),
            [
                "route", "class", "title", "busy", "detail", "bounds", "tip", "position", "x",
                "radius", "line", "rows",
            ]
        );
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
    fn svg_path_d_attribute_selects_path_context() {
        let template = parsed("<svg><path d={@line}/></svg>");
        assert_eq!(template.slots.len(), 1);
        assert_eq!(template.slots[0].context, Context::Path);
        assert_eq!(template.slots[0].attribute, "d");
        let fragment = tokenize_in("<path d={@line}/>", true).unwrap();
        assert_eq!(fragment.slots[0].context, Context::Path);
        assert!(tokenize("<div d={@data}></div>").is_err());
        assert!(tokenize("<svg><polygon points={@pts}/></svg>").is_err());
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
        // Each source names the parser rule that must reject it, with the
        // exact diagnostic coordinate, so an unrelated earlier error or a
        // block-level (rather than brace-level) position cannot satisfy it.
        for (source, expected) in [
            (
                "<div class=\"{@label}\">value</div>",
                "must occupy its complete unquoted value: class={@field} at line 1, column 13",
            ),
            (
                "<div class=prefix{@label}>value</div>",
                "must occupy its complete value at line 1, column 18",
            ),
            (
                "<div title=\">\" class=\"{@label}\">value</div>",
                "must occupy its complete unquoted value: class={@field} at line 1, column 23",
            ),
            (
                "<div class=\"ok\">\n  <span title=\"x{@y}\">t</span>\n</div>",
                "must occupy its complete unquoted value: title={@field} at line 2, column 17",
            ),
            (
                "<script>{@label}</script>",
                "element \"script\" is unsupported in Rust component templates; load assets in the application layout at line 1, column 1",
            ),
            (
                "<svg><script>{@label}</script></svg>",
                "element \"script\" is unsupported in Rust component templates; load assets in the application layout at line 1, column 6",
            ),
            (
                "<style>{@label}</style>",
                "element \"style\" is unsupported in Rust component templates; load assets in the application layout at line 1, column 1",
            ),
            (
                "<title>{@label}</title>",
                "unsupported HTML component element \"title\"; document and executable contexts belong in the application layout at line 1, column 1",
            ),
            (
                "<textarea>{@label}</textarea>",
                "dynamic slots in textarea content are unsupported at line 1, column 11",
            ),
            (
                "<!-- {@label} -->",
                "dynamic slots in HTML comments are unsupported at line 1, column 6",
            ),
            (
                "<div style={@css}></div>",
                "dynamic attribute \"style\" is unsupported; executable contexts, arbitrary URLs and event names are not accepted at line 1, column 12",
            ),
            (
                "<div onclick={@handler}></div>",
                "dynamic attribute \"onclick\" is unsupported; executable contexts, arbitrary URLs and event names are not accepted at line 1, column 14",
            ),
            (
                "<iframe src=\"https://x\"></iframe>",
                "element \"iframe\" is unsupported in Rust component templates; load assets in the application layout at line 1, column 1",
            ),
            (
                "<div srcdoc={@body}></div>",
                "dynamic attribute \"srcdoc\" is unsupported; executable contexts, arbitrary URLs and event names are not accepted at line 1, column 13",
            ),
            (
                "<img src={@url}>",
                "dynamic attribute \"src\" is unsupported; executable contexts, arbitrary URLs and event names are not accepted at line 1, column 10",
            ),
            (
                "<svg><rect fill={@paint}/></svg>",
                "dynamic SVG attribute \"fill\" is unsupported; use a reviewed typed geometry context or static palette classes at line 1, column 17",
            ),
            (
                "<svg><rect d={@line}/></svg>",
                "dynamic SVG attribute \"d\" is unsupported; use a reviewed typed geometry context or static palette classes at line 1, column 14",
            ),
            (
                "<svg d={@line}></svg>",
                "dynamic SVG attribute \"d\" is unsupported; use a reviewed typed geometry context or static palette classes at line 1, column 8",
            ),
            (
                "<svg><g transform=\"translate({@x} 0)\"></g></svg>",
                "must occupy its complete unquoted value: transform={@field} at line 1, column 30",
            ),
            (
                "<button phx-click={@event}>Go</button>",
                "dynamic attribute \"phx-click\" is unsupported; executable contexts, arbitrary URLs and event names are not accepted at line 1, column 19",
            ),
            (
                "<div {@attributes}></div>",
                "attribute spreads are unsupported at line 1, column 6",
            ),
            (
                "<{@element}></{@element}>",
                "expected a static HTML/SVG element name at line 1, column 1",
            ),
            (
                "<div>{some_expression}</div>",
                "only {@field} slots are supported; use typed components for conditional content at line 1, column 6",
            ),
            (
                "<div>{@field + 1}</div>",
                "expected one assigns field after @; template expressions are unsupported at line 1, column 6",
            ),
            (
                "<div>{@field</div>",
                "unclosed template slot at line 1, column 6",
            ),
            (
                "<div>}</div>",
                "unexpected closing template brace at line 1, column 6",
            ),
            (
                "<div><span></div>",
                "closing element div does not match span at line 1, column 12",
            ),
            ("<div>", "unclosed element div at end of template"),
        ] {
            let Err(message) = tokenize(source) else {
                panic!("accepted {source:?}");
            };
            assert!(
                message.contains(expected),
                "rejecting {source:?} reported {message:?}, expected {expected:?}"
            );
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
        let duplicate_tag = derive_event(syn::parse_quote!(
            enum Event {
                A,
                #[live_event(rename = "a")]
                B,
            }
        ))
        .expect_err("duplicate tag must fail")
        .to_string();
        assert!(duplicate_tag.contains("unique"), "got {duplicate_tag:?}");
        let tuple_variant = derive_event(syn::parse_quote!(
            enum Event {
                Tuple(i64),
            }
        ))
        .expect_err("tuple variant must fail")
        .to_string();
        assert!(
            tuple_variant.contains("require unit or named fields"),
            "got {tuple_variant:?}"
        );
        let enum_attr = derive_event(syn::parse_quote!(
            #[live_event(rename = "x")]
            enum Event {
                A,
            }
        ))
        .expect_err("enum-level live_event attribute must fail")
        .to_string();
        assert!(
            enum_attr.contains("belong on variants, not on the enum"),
            "got {enum_attr:?}"
        );
        let struct_field_attr = derive_event(syn::parse_quote!(
            enum Event {
                A {
                    #[live_event(rename = "x")]
                    value: i64,
                },
            }
        ))
        .expect_err("variant-field live_event attribute must fail")
        .to_string();
        assert!(
            struct_field_attr.contains("options belong on variants, not on fields"),
            "got {struct_field_attr:?}"
        );
        let generic = derive_assigns(syn::parse_quote!(
            struct Assigns<T> {
                field: T,
            }
        ))
        .expect_err("generic assigns struct must fail")
        .to_string();
        assert!(generic.contains("generic"), "got {generic:?}");
        let dup_inline = derive_event(syn::parse_quote!(
            enum Event {
                #[live_event(rename = "first", rename = "second")]
                A,
            }
        ))
        .expect_err("duplicate inline rename must fail")
        .to_string();
        assert!(dup_inline.contains("duplicate"), "got {dup_inline:?}");
        let dup_attrs = derive_event(syn::parse_quote!(
            enum Event {
                #[live_event(rename = "first")]
                #[live_event(rename = "second")]
                A,
            }
        ))
        .expect_err("duplicate attribute rename must fail")
        .to_string();
        assert!(dup_attrs.contains("duplicate"), "got {dup_attrs:?}");
    }

    #[test]
    fn raw_text_scans_mixed_case_and_many_elements() {
        let mixed = parsed("<textarea>a < b 日本語</TEXTAREA><div>{@label}</div>");
        assert_eq!(mixed.slots.len(), 1);
        assert_eq!(
            mixed.statics,
            ["<textarea>a < b 日本語</TEXTAREA><div>", "</div>"]
        );
        assert!(tokenize("<textarea>unclosed").is_err());
        assert!(tokenize("<textarea>ok {@bad}</TEXTAREA>").is_err());

        let mut many = String::from("<main>");
        for _ in 0..200 {
            many.push_str("<textarea>static {text}</textarea>");
        }
        many.push_str("{@label}</main>");
        let parsed_many = parsed(&many);
        assert_eq!(parsed_many.slots.len(), 1);
    }

    // Token smoke: checks that emitted template and derive token streams contain
    // the expected slot, field, and `budget . nested` helper names (rather than
    // asserting runtime argument custody; repeated single-slot budget exhaustion
    // is covered in dreamvm-liveview's structural_roundtrip suite).
    #[test]
    fn emitted_tokens_contain_expected_slot_field_and_budget_helper_names() {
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
        assert!(code.contains("__private"));
        assert!(code.contains("Present"));
        assert!(code.contains("render_content"));
        assert!(code.contains("__new"));
        let assigns = derive_assigns(syn::parse_quote!(
            struct A {
                count: i64,
            }
        ))
        .unwrap()
        .to_string();
        assert!(assigns.contains("read_named_field"));
        assert!(assigns.contains("payload . assign_with_budget"));
        assert!(assigns.contains("write_named_field"));
        assert!(assigns.contains("budget . nested"));
    }

    #[test]
    fn raw_text_close_requires_tag_delimiter_and_ignores_prefix_tags() {
        assert_eq!(
            find_raw_text_close(b"body </stylefoo> still style </style>", b"style"),
            Some(29)
        );
        assert_eq!(
            find_raw_text_close(b"body </scriptbar> more </script >", b"script"),
            Some(23)
        );
        assert_eq!(find_raw_text_close(b"body </stylefoo>", b"style"), None);
        assert_eq!(
            find_raw_text_close(b"body </textarea_extra> ok </textarea\n>", b"textarea"),
            Some(26)
        );
        // End-to-end tokenizer accepts `</textareafoo>` inside `<textarea>` without
        // prematurely closing the raw-text element.
        let parsed_ta = parsed("<textarea>literal </textareafoo> {braces}</textarea><p>{@x}</p>");
        assert_eq!(parsed_ta.slots.len(), 1);
        assert_eq!(
            parsed_ta.statics,
            [
                "<textarea>literal </textareafoo> {braces}</textarea><p>",
                "</p>"
            ]
        );
        // Dynamic slot after a fake `</textareafoo>` inside `<textarea>` is still caught.
        assert!(tokenize("<textarea></textareafoo>{@bad}</textarea>").is_err());
    }

    #[test]
    fn derive_field_generates_struct_and_enum_codecs_with_renames() {
        let enum_tokens = derive_field(syn::parse_quote!(
            enum ServerInfo {
                Ping,
                #[field(rename = "sample_batch")]
                Sample {
                    service: String,
                    latency_ms: u32,
                },
            }
        ))
        .unwrap()
        .to_string();
        assert!(enum_tokens.contains("impl :: dreamvm_liveview :: Field for ServerInfo"));
        assert!(!enum_tokens.contains("LiveEvent"));
        assert!(enum_tokens.contains("\"sample_batch\""));
        assert!(enum_tokens.contains("__private :: enum_tag"));

        let struct_tokens = derive_field(syn::parse_quote!(
            struct MetricRecord {
                count: usize,
                ratio: f64,
            }
        ))
        .unwrap()
        .to_string();
        assert!(struct_tokens.contains("impl :: dreamvm_liveview :: Field for MetricRecord"));
        assert!(struct_tokens.contains("__private :: read_named_field"));
        assert!(struct_tokens.contains("__private :: write_named_field"));

        assert!(
            derive_field(syn::parse_quote!(
                enum Bad {
                    Tuple(i64),
                }
            ))
            .is_err()
        );
        assert!(
            derive_field(syn::parse_quote!(
                struct Generic<T> {
                    v: T,
                }
            ))
            .is_err()
        );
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
        // Ordinary text can spell literal braces with character references.
        let refs = parsed("<div>&#123;literal&#125;</div>");
        assert_eq!(refs.slots.len(), 0);
        assert_eq!(refs.statics, ["<div>&#123;literal&#125;</div>"]);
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

    #[test]
    fn time_datetime_attribute_is_allowed_only_on_time_element() {
        let template = parsed("<time datetime={@ts}>{@label}</time>");
        assert_eq!(template.slots[0].context, Context::AttributeText);
        assert_eq!(template.slots[0].attribute, "datetime");

        let Err(err) = tokenize("<div datetime={@ts}></div>") else {
            panic!("accepted datetime on <div>");
        };
        assert!(
            err.contains("dynamic datetime is only supported on <time>"),
            "got {err}"
        );
        let Err(err2) = tokenize("<span datetime={@ts}></span>") else {
            panic!("accepted datetime on <span>");
        };
        assert!(err2.contains("<span>"), "got {err2}");
    }

    #[test]
    fn href_uses_href_context_while_action_uses_route() {
        let template = parsed("<a href={@link}>go</a><form action={@dest}></form>");
        assert_eq!(template.slots[0].context, Context::Href);
        assert_eq!(template.slots[1].context, Context::Route);
    }

    #[test]
    fn static_href_and_action_reject_dangerous_values() {
        for (source, expected) in [
            (
                "<a href=\"javascript:alert(1)\">x</a>",
                "scheme \"javascript\" is not permitted",
            ),
            (
                "<a href=\"&#106;avascript:alert(1)\">x</a>",
                "scheme \"javascript\" is not permitted",
            ),
            (
                "<a href=\"//evil.com\">x</a>",
                "protocol-relative URLs are not permitted",
            ),
            (
                "<form action=\"https://evil.com\"></form>",
                "action must be a rooted internal path",
            ),
            (
                "<a href=\"data:text/html,<script>alert(1)</script>\">x</a>",
                "scheme \"data\" is not permitted",
            ),
        ] {
            let Err(err) = tokenize(source) else {
                panic!("accepted {source:?}");
            };
            assert!(
                err.contains(expected),
                "rejecting {source:?}: got {err:?}, expected {expected:?}"
            );
        }
        assert!(tokenize("<a href=\"/safe/path\">ok</a>").is_ok());
        assert!(tokenize("<a href=\"https://example.com\">ok</a>").is_ok());
        assert!(tokenize("<a href=\"#anchor\">ok</a>").is_ok());
        assert!(tokenize("<a href=\"?query=1\">ok</a>").is_ok());
        assert!(tokenize("<form action=\"/submit\"></form>").is_ok());
        // Mixed-case schemes.
        assert!(tokenize("<a href=\"Https://example.com\">ok</a>").is_ok());
        assert!(tokenize("<a href=\"HTTP://example.com\">ok</a>").is_ok());
    }

    #[test]
    fn html_entity_decoding_is_correct() {
        assert_eq!(decode_html_entities("plain text"), "plain text");
        assert_eq!(decode_html_entities("&amp;"), "&");
        assert_eq!(decode_html_entities("&lt;&gt;"), "<>");
        assert_eq!(decode_html_entities("&quot;&apos;"), "\"'");
        assert_eq!(decode_html_entities("&#106;avascript"), "javascript");
        assert_eq!(decode_html_entities("&#x6A;avascript"), "javascript");
        assert_eq!(decode_html_entities("&colon;"), ":");
        assert_eq!(decode_html_entities("&Tab;&NewLine;"), "\t\n");
        assert_eq!(decode_html_entities("&nbsp;"), "\u{00A0}");
        assert_eq!(decode_html_entities("&copy;"), "\u{00A9}");
        assert_eq!(decode_html_entities("&mdash;"), "\u{2014}");
    }

    #[test]
    fn whatwg_non_legacy_entities_require_semicolon() {
        assert_eq!(decode_html_entities("/&sol=1"), "/&sol=1");
        assert_eq!(decode_html_entities("/a&Tab=1"), "/a&Tab=1");
        assert_eq!(decode_html_entities("&bsol"), "&bsol");
        assert_eq!(decode_html_entities("&colon"), "&colon");
        assert_eq!(decode_html_entities("&apos"), "&apos");
        assert_eq!(decode_html_entities("&sol;"), "/");
        assert_eq!(decode_html_entities("&Tab;"), "\t");
    }

    #[test]
    fn whatwg_legacy_entities_attribute_value_rules() {
        assert_eq!(decode_html_entities("&amp=1"), "&amp=1");
        assert_eq!(decode_html_entities("&lt="), "&lt=");
        assert_eq!(decode_html_entities("&nbsp=x"), "&nbsp=x");
        assert_eq!(decode_html_entities("&copy=1"), "&copy=1");
        assert_eq!(decode_html_entities("&reg=1"), "&reg=1");
        assert_eq!(decode_html_entities("&COPY=1"), "&COPY=1");
        assert_eq!(decode_html_entities("&REG=1"), "&REG=1");
        assert_eq!(decode_html_entities("&amp"), "&");
        assert_eq!(decode_html_entities("a&ampb"), "a&ampb");
    }

    #[test]
    fn whatwg_numeric_entity_edge_cases() {
        assert_eq!(decode_html_entities("&#47;evil.com"), "/evil.com");
        assert_eq!(decode_html_entities("&#47evil.com"), "/evil.com");
        assert_eq!(decode_html_entities("&#00000000047;evil.com"), "/evil.com");
        assert_eq!(decode_html_entities("&#106avascript:"), "javascript:");
        assert_eq!(decode_html_entities("/a&b&#10;c"), "/a&b\nc");
        assert_eq!(decode_html_entities("&#0;"), "\u{FFFD}");
        assert_eq!(decode_html_entities("&#x110000;"), "\u{FFFD}");
    }

    #[test]
    fn entity_size_boundary_65536_vs_65537() {
        let path_65536 = format!("/{}", "a".repeat(65_535));
        assert_eq!(path_65536.len(), 65_536);
        assert!(validate_static_url(&path_65536, "href", &path_65536, 0).is_ok());

        let path_65537 = format!("/{}", "a".repeat(65_536));
        assert_eq!(path_65537.len(), 65_537);
        assert!(validate_static_url(&path_65537, "href", &path_65537, 0).is_err());
    }

    #[test]
    fn assigns_derive_rejects_reserved_field_names() {
        let flash_err = derive_assigns(syn::parse_quote!(
            struct Bad {
                flash: String,
            }
        ))
        .expect_err("flash field must be rejected")
        .to_string();
        assert!(
            flash_err.contains("reserved by Phoenix") && flash_err.contains("put_flash"),
            "got {flash_err:?}"
        );

        let live_action_err = derive_assigns(syn::parse_quote!(
            struct Bad {
                live_action: String,
            }
        ))
        .expect_err("live_action field must be rejected")
        .to_string();
        assert!(
            live_action_err.contains("reserved by Phoenix")
                && live_action_err.contains("live_action()"),
            "got {live_action_err:?}"
        );

        let streams_err = derive_assigns(syn::parse_quote!(
            struct Bad {
                streams: Vec<String>,
            }
        ))
        .expect_err("streams field must be rejected")
        .to_string();
        assert!(
            streams_err.contains("owned by Phoenix LiveView") && streams_err.contains("LiveStream"),
            "got {streams_err:?}"
        );
    }
}
