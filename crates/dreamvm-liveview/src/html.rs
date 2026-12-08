//! Contextual HTML encoders. Text and attributes never accept raw markup.

use std::fmt::Display;

use crate::{Dynamic, Field, MapValueRef, ProjectionBudget, Value, ViewError};

/// Escape a display value for standalone text. Rendering uses the bounded form.
pub fn escaped(value: &impl Display) -> String {
    escape_unchecked(&value.to_string())
}

fn escape_unchecked(text: &str) -> String {
    let mut result = String::new();
    for ch in text.chars() {
        match ch {
            '&' => result.push_str("&amp;"),
            '<' => result.push_str("&lt;"),
            '>' => result.push_str("&gt;"),
            '"' => result.push_str("&quot;"),
            '\'' => result.push_str("&#39;"),
            other => result.push(other),
        }
    }
    result
}

pub(crate) fn escape_bounded(text: &str, b: &ProjectionBudget) -> Result<String, ViewError> {
    escape_context(text, None, b)
}

fn escape_context(
    text: &str,
    name: Option<&'static str>,
    b: &ProjectionBudget,
) -> Result<String, ViewError> {
    b.nodes(1)?;
    if text.len() > b.limits.binary_bytes {
        return Err(ViewError::LimitExceeded);
    }
    let escaped = text
        .chars()
        .try_fold(0usize, |n, c| {
            n.checked_add(match c {
                '&' => 5,
                '<' | '>' => 4,
                '"' => 6,
                '\'' => 5,
                _ => c.len_utf8(),
            })
        })
        .ok_or(ViewError::LimitExceeded)?;
    let length = escaped
        .checked_add(name.map_or(0, |name| name.len() + 4))
        .ok_or(ViewError::LimitExceeded)?;
    if length > b.limits.binary_bytes {
        return Err(ViewError::LimitExceeded);
    }
    b.bytes(length)?;
    let mut out = String::new();
    out.try_reserve(length)
        .map_err(|_| ViewError::AllocationRefused)?;
    if let Some(name) = name {
        out.push(' ');
        out.push_str(name);
        out.push_str("=\"");
    }
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            other => out.push(other),
        }
    }
    if name.is_some() {
        out.push('"');
    }
    Ok(out)
}

pub(crate) const MAX_ROUTE_BYTES: usize = 65_536;

pub(crate) fn validate_route_str(source: &str) -> Result<(), ViewError> {
    if !source.starts_with('/') || source.starts_with("//") || source.len() > MAX_ROUTE_BYTES {
        return Err(ViewError::InvalidRoute);
    }
    validate_encoded(source.as_bytes(), true)
}

fn hex_digit(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn validate_encoded(bytes: &[u8], local_path: bool) -> Result<(), ViewError> {
    if bytes
        .iter()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace() || *b == b'\\')
    {
        return Err(ViewError::InvalidRoute);
    }
    for ch in std::str::from_utf8(bytes).unwrap_or("").chars() {
        if ch.is_whitespace() || ch.is_control() {
            return Err(ViewError::InvalidRoute);
        }
    }
    let mut i = 0;
    let mut in_path = local_path;
    while i < bytes.len() {
        if matches!(bytes[i], b'?' | b'#') {
            in_path = false;
        }
        if bytes[i] == b'%' {
            let Some(hex) = bytes.get(i + 1..i + 3) else {
                return Err(ViewError::InvalidRoute);
            };
            let Some(value) = hex_digit(hex[0])
                .zip(hex_digit(hex[1]))
                .map(|(a, b)| a * 16 + b)
            else {
                return Err(ViewError::InvalidRoute);
            };
            if value.is_ascii_control() || value == 0x7F {
                return Err(ViewError::InvalidRoute);
            }
            if in_path && matches!(value, b'\\' | b'/') {
                return Err(ViewError::InvalidRoute);
            }
            i += 2;
        }
        i += 1;
    }
    Ok(())
}

pub(crate) fn validate_external_str(source: &str) -> Result<(), ViewError> {
    if source.len() > MAX_ROUTE_BYTES {
        return Err(ViewError::InvalidRoute);
    }
    let scheme = |prefix: &str| {
        source
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
            .then(|| &source[prefix.len()..])
    };
    let rest = scheme("https://")
        .or_else(|| scheme("http://"))
        .ok_or(ViewError::InvalidRoute)?;
    let authority = &rest[..rest.find(['/', '?', '#']).unwrap_or(rest.len())];
    if !valid_authority(authority) {
        return Err(ViewError::InvalidRoute);
    }
    validate_encoded(source.as_bytes(), false)
}

fn valid_authority(authority: &str) -> bool {
    let (host_ok, port) = match authority.strip_prefix('[') {
        Some(bracketed) => match bracketed.split_once(']') {
            Some((ip, port)) => (ip.parse::<std::net::Ipv6Addr>().is_ok(), port),
            None => return false,
        },
        None => {
            let end = authority.find(':').unwrap_or(authority.len());
            let host = &authority[..end];
            let host_ok =
                !host.is_empty() && !host.contains(['@', '%', '[', ']']) && valid_hostname(host);
            (host_ok, &authority[end..])
        }
    };
    host_ok
        && (port.is_empty()
            || port.strip_prefix(':').is_some_and(|digits| {
                !digits.is_empty()
                    && digits.bytes().all(|b| b.is_ascii_digit())
                    && digits.parse::<u16>().is_ok()
            }))
}

fn valid_hostname(host: &str) -> bool {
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

pub(crate) fn validate_href_str(source: &str) -> Result<(), ViewError> {
    if source.starts_with('/') {
        validate_route_str(source)
    } else if source.starts_with('#') || source.starts_with('?') {
        if source.len() > MAX_ROUTE_BYTES {
            return Err(ViewError::InvalidRoute);
        }
        validate_encoded(source.as_bytes(), false)
    } else {
        validate_external_str(source)
    }
}

/// Checked same-origin path. It is a navigation value, never authorization.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InternalRoute(String);

impl InternalRoute {
    /// Validate an already encoded local path and optional query/fragment.
    /// Encoded backslashes are data in query/fragment, but remain forbidden in
    /// the path. Raw backslashes and raw/encoded ASCII controls are rejected.
    /// Validation preserves admitted bytes and never decodes the route.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidRoute`] for external, ambiguous, malformed or oversized route syntax.
    pub fn parse<'a>(text: impl Into<std::borrow::Cow<'a, str>>) -> Result<Self, ViewError> {
        let cow = text.into();
        validate_route_str(&cow)?;
        Ok(Self(cow.into_owned()))
    }

    /// Build a local route by percent-encoding each path segment.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidRoute`] if an encoded segment or complete destination violates the local-route policy.
    pub fn from_segments(
        segments: impl IntoIterator<Item = impl AsRef<str>>,
    ) -> Result<Self, ViewError> {
        let mut text = String::new();
        for segment in segments {
            if text.len() >= MAX_ROUTE_BYTES {
                return Err(ViewError::InvalidRoute);
            }
            text.push('/');
            for byte in segment.as_ref().bytes() {
                if byte.is_ascii_alphanumeric() || b"-._~".contains(&byte) {
                    if text.len() >= MAX_ROUTE_BYTES {
                        return Err(ViewError::InvalidRoute);
                    }
                    text.push(char::from(byte));
                } else {
                    if text.len() + 3 > MAX_ROUTE_BYTES {
                        return Err(ViewError::InvalidRoute);
                    }
                    use std::fmt::Write;
                    write!(&mut text, "%{byte:02X}").map_err(|_| ViewError::InvalidRoute)?;
                }
            }
        }
        if text.is_empty() {
            text.push('/');
        }
        Self::parse(text)
    }

    /// Borrow the validated encoded destination.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Field for InternalRoute {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        Self::parse(String::read(v, b)?)
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        self.0.write(b)
    }
}

impl Display for InternalRoute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Checked absolute `https://` or `http://` destination for a link `href`.
///
/// It is a navigation syntax check, never an authorization or allowlist of
/// trusted sites. Any other scheme (`javascript:`, `data:`, ...) and
/// scheme-relative `//host` URLs are rejected.
///
/// ```
/// use dreamvm_liveview::ExternalUrl;
/// let docs = ExternalUrl::parse("https://hexdocs.pm/phoenix_live_view/?q=flash#top").unwrap();
/// assert_eq!(docs.as_str(), "https://hexdocs.pm/phoenix_live_view/?q=flash#top");
/// assert!(ExternalUrl::parse("javascript:alert(1)").is_err());
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalUrl(String);

impl ExternalUrl {
    /// Validate an already encoded absolute HTTP(S) URL without decoding it.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidRoute`] for another scheme, a missing or
    /// ambiguous authority, malformed or oversized URL syntax.
    pub fn parse<'a>(text: impl Into<std::borrow::Cow<'a, str>>) -> Result<Self, ViewError> {
        let cow = text.into();
        validate_external_str(&cow)?;
        Ok(Self(cow.into_owned()))
    }

    /// Borrow the validated encoded destination.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Field for ExternalUrl {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        Self::parse(String::read(v, b)?)
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        self.0.write(b)
    }
}

impl Display for ExternalUrl {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

/// Either an [`InternalRoute`] or an [`ExternalUrl`]. Dynamic `href` attributes
/// use this type; navigation helpers (`push_navigate`, `push_patch`) and
/// `<form action>` stay on `InternalRoute`.
///
/// Valid forms: rooted internal paths (`/path`), fragment-only (`#anchor`),
/// query-only (`?query`), and validated external `http://`/`https://` URLs.
/// All constructors validate their input; there is no unchecked path.
///
/// ```
/// use dreamvm_liveview::Href;
/// assert!(Href::parse("/internal/path").is_ok());
/// assert!(Href::parse("#anchor").is_ok());
/// assert!(Href::parse("?query=1").is_ok());
/// assert!(Href::parse("https://example.com/path").is_ok());
/// assert!(Href::parse("javascript:alert(1)").is_err());
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Href(HrefInner);

#[derive(Clone, Debug, PartialEq, Eq)]
enum HrefInner {
    Internal(InternalRoute),
    FragmentOrQuery(String),
    External(ExternalUrl),
}

impl Href {
    /// Parse any valid `href` form.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidRoute`] for invalid URL syntax.
    pub fn parse<'a>(text: impl Into<std::borrow::Cow<'a, str>>) -> Result<Self, ViewError> {
        let cow = text.into();
        if cow.starts_with('/') {
            Ok(Self(HrefInner::Internal(InternalRoute::parse(cow)?)))
        } else if cow.starts_with('#') || cow.starts_with('?') {
            validate_href_str(&cow)?;
            Ok(Self(HrefInner::FragmentOrQuery(cow.into_owned())))
        } else {
            Ok(Self(HrefInner::External(ExternalUrl::parse(cow)?)))
        }
    }

    /// Validated fragment-only reference (`#anchor`).
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidRoute`] if the text does not start with `#`
    /// or contains prohibited characters.
    pub fn fragment<'a>(text: impl Into<std::borrow::Cow<'a, str>>) -> Result<Self, ViewError> {
        let cow = text.into();
        if !cow.starts_with('#') {
            return Err(ViewError::InvalidRoute);
        }
        validate_href_str(&cow)?;
        Ok(Self(HrefInner::FragmentOrQuery(cow.into_owned())))
    }

    /// Validated query-only reference (`?key=value`).
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidRoute`] if the text does not start with `?`
    /// or contains prohibited characters.
    pub fn query<'a>(text: impl Into<std::borrow::Cow<'a, str>>) -> Result<Self, ViewError> {
        let cow = text.into();
        if !cow.starts_with('?') {
            return Err(ViewError::InvalidRoute);
        }
        validate_href_str(&cow)?;
        Ok(Self(HrefInner::FragmentOrQuery(cow.into_owned())))
    }

    /// Borrow the validated encoded destination.
    #[must_use]
    pub fn as_str(&self) -> &str {
        match &self.0 {
            HrefInner::Internal(r) => r.as_str(),
            HrefInner::FragmentOrQuery(s) => s,
            HrefInner::External(u) => u.as_str(),
        }
    }
}

impl From<InternalRoute> for Href {
    fn from(r: InternalRoute) -> Self {
        Self(HrefInner::Internal(r))
    }
}

impl From<ExternalUrl> for Href {
    fn from(u: ExternalUrl) -> Self {
        Self(HrefInner::External(u))
    }
}

impl Field for Href {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        Self::parse(String::read(v, b)?)
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        self.as_str().to_owned().write(b)
    }
}

impl Display for Href {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

mod sealed {
    pub trait Sealed {}
    impl Sealed for super::Href {}
    impl Sealed for super::InternalRoute {}
    impl Sealed for super::ExternalUrl {}
}

/// Sealed attribute encoder for `href` attributes. Dynamic `href` accepts
/// [`Href`], [`InternalRoute`], or [`ExternalUrl`].
pub trait AttributeHref: Field + sealed::Sealed {
    /// Borrow the validated URL text.
    fn href_text(&self) -> &str;
}

impl AttributeHref for Href {
    fn href_text(&self) -> &str {
        self.as_str()
    }
}

impl AttributeHref for InternalRoute {
    fn href_text(&self) -> &str {
        self.as_str()
    }
}

impl AttributeHref for ExternalUrl {
    fn href_text(&self) -> &str {
        self.as_str()
    }
}

/// Validated `href` attribute with HTML escaping.
///
/// # Errors
/// Returns [`ViewError::InvalidField`] outside href, or size/allocation errors.
#[doc(hidden)]
pub fn attribute_href<T: AttributeHref>(
    v: &T,
    name: &'static str,
    b: &ProjectionBudget,
) -> Result<Dynamic, ViewError> {
    if !name.eq_ignore_ascii_case("href") {
        return Err(ViewError::InvalidField);
    }
    attribute(v.href_text(), name, b)
}

/// Typed attribute encoders supporting both direct values and `Option<T>`.
/// `None` omits the entire attribute (the leading space included in the
/// dynamic slot), producing an empty binary that `dispatch.rs:645` encodes
/// as `<<>>` — never `nil` = `Unchanged`.
pub mod presence {
    use super::*;

    mod sealed_present {
        use super::*;

        pub trait SealedPresent<Kind> {}

        impl<T: AttributeText> SealedPresent<Text> for T {}
        impl SealedPresent<Boolean> for bool {}
        impl SealedPresent<Route> for InternalRoute {}
        impl<T: AttributeHref> SealedPresent<HrefKind> for T {}
        impl<T: AttributeNumber> SealedPresent<Number> for T {}
        impl SealedPresent<ViewBoxKind> for ViewBox {}
        impl SealedPresent<TranslateKind> for Translate {}
        impl SealedPresent<SvgPathKind> for SvgPath {}

        impl<T: AttributeText> SealedPresent<Text> for Option<T> {}
        impl SealedPresent<Boolean> for Option<bool> {}
        impl SealedPresent<Route> for Option<InternalRoute> {}
        impl<T: AttributeHref> SealedPresent<HrefKind> for Option<T> {}
        impl<T: AttributeNumber> SealedPresent<Number> for Option<T> {}
        impl SealedPresent<ViewBoxKind> for Option<ViewBox> {}
        impl SealedPresent<TranslateKind> for Option<Translate> {}
        impl SealedPresent<SvgPathKind> for Option<SvgPath> {}
    }

    /// Encode an attribute value: direct types render normally, `Option`
    /// types render `Some` normally and omit on `None`.
    pub trait Present<Kind>: sealed_present::SealedPresent<Kind> + Field {
        /// Encode the attribute, or produce an empty dynamic when absent.
        ///
        /// # Errors
        /// Returns [`ViewError`] when the budget is exhausted or the value is invalid.
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError>;
    }

    /// Text attribute kind marker.
    pub struct Text;
    /// Boolean attribute kind marker.
    pub struct Boolean;
    /// Internal route attribute kind marker.
    pub struct Route;
    /// Href attribute kind marker.
    pub struct HrefKind;
    /// Numeric attribute kind marker.
    pub struct Number;
    /// SVG viewBox attribute kind marker.
    pub struct ViewBoxKind;
    /// Translate attribute kind marker.
    pub struct TranslateKind;
    /// SVG path attribute kind marker.
    pub struct SvgPathKind;

    fn omitted(b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
        b.nodes(1)?;
        Ok(Dynamic::empty())
    }

    // -- Direct-type Present impls --

    impl<T: AttributeText> Present<Text> for T {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            attribute_text(self, name, b)
        }
    }

    impl Present<Boolean> for bool {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            attribute_boolean(self, name, b)
        }
    }

    impl Present<Route> for InternalRoute {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            attribute_route(self, name, b)
        }
    }

    impl<T: AttributeHref> Present<HrefKind> for T {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            attribute_href(self, name, b)
        }
    }

    impl<T: AttributeNumber> Present<Number> for T {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            attribute_number(self, name, b)
        }
    }

    impl Present<ViewBoxKind> for ViewBox {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            attribute_view_box(self, name, b)
        }
    }

    impl Present<TranslateKind> for Translate {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            attribute_translate(self, name, b)
        }
    }

    impl Present<SvgPathKind> for SvgPath {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            attribute_svg_path(self, name, b)
        }
    }

    // -- Option<T> Present impls --

    impl<T: AttributeText> Present<Text> for Option<T> {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            match self {
                Some(v) => attribute_text(v, name, b),
                None => omitted(b),
            }
        }
    }

    impl Present<Boolean> for Option<bool> {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            match self {
                Some(v) => attribute_boolean(v, name, b),
                None => omitted(b),
            }
        }
    }

    impl Present<Route> for Option<InternalRoute> {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            match self {
                Some(v) => attribute_route(v, name, b),
                None => omitted(b),
            }
        }
    }

    impl<T: AttributeHref> Present<HrefKind> for Option<T> {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            match self {
                Some(v) => attribute_href(v, name, b),
                None => omitted(b),
            }
        }
    }

    impl<T: AttributeNumber> Present<Number> for Option<T> {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            match self {
                Some(v) => attribute_number(v, name, b),
                None => omitted(b),
            }
        }
    }

    impl Present<ViewBoxKind> for Option<ViewBox> {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            match self {
                Some(v) => attribute_view_box(v, name, b),
                None => omitted(b),
            }
        }
    }

    impl Present<TranslateKind> for Option<Translate> {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            match self {
                Some(v) => attribute_translate(v, name, b),
                None => omitted(b),
            }
        }
    }

    impl Present<SvgPathKind> for Option<SvgPath> {
        fn present(&self, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
            match self {
                Some(v) => attribute_svg_path(v, name, b),
                None => omitted(b),
            }
        }
    }
}

/// Finite SVG geometry value. The field protocol uses its canonical text form.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SvgNumber(f64);

impl SvgNumber {
    /// Reject NaN and infinities before they enter a template.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidField`] for NaN or either infinity.
    pub fn new(value: f64) -> Result<Self, ViewError> {
        if value.is_finite() {
            Ok(Self(value))
        } else {
            Err(ViewError::InvalidField)
        }
    }

    /// Read the finite geometry value.
    #[must_use]
    pub fn get(self) -> f64 {
        self.0
    }
}

impl Display for SvgNumber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Field for SvgNumber {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        Self::new(
            String::read(v, b)?
                .parse()
                .map_err(|_| ViewError::InvalidField)?,
        )
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        self.to_string().write(b)
    }
}

/// Four finite numbers for a viewBox.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewBox {
    /// Horizontal origin.
    pub x: SvgNumber,
    /// Vertical origin.
    pub y: SvgNumber,
    /// Width.
    pub width: SvgNumber,
    /// Height.
    pub height: SvgNumber,
}

/// A narrowly typed SVG translation; no arbitrary transform strings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Translate {
    /// Horizontal displacement.
    pub x: SvgNumber,
    /// Vertical displacement.
    pub y: SvgNumber,
}

impl Display for ViewBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {} {} {}", self.x, self.y, self.width, self.height)
    }
}

impl Display for Translate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "translate({} {})", self.x, self.y)
    }
}

impl ViewBox {
    /// Parse the canonical whitespace-separated `x y width height` form shared
    /// by the Field and native codec families.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidField`] for missing, unparsable or extra numbers.
    pub(crate) fn parse_str(text: &str) -> Result<Self, ViewError> {
        let mut parts = text.split_ascii_whitespace();
        let mut next = || {
            SvgNumber::new(
                parts
                    .next()
                    .ok_or(ViewError::InvalidField)?
                    .parse()
                    .map_err(|_| ViewError::InvalidField)?,
            )
        };
        let result = Self {
            x: next()?,
            y: next()?,
            width: next()?,
            height: next()?,
        };
        if parts.next().is_some() {
            return Err(ViewError::InvalidField);
        }
        Ok(result)
    }
}

impl Field for ViewBox {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        Self::parse_str(&String::read(v, b)?)
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        self.to_string().write(b)
    }
}

impl Translate {
    /// Parse the canonical `translate(x y)` form shared by the Field and
    /// native codec families.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidField`] for a missing wrapper, unparsable or extra numbers.
    pub(crate) fn parse_str(text: &str) -> Result<Self, ViewError> {
        let inner = text
            .strip_prefix("translate(")
            .and_then(|s| s.strip_suffix(')'))
            .ok_or(ViewError::InvalidField)?;
        let mut parts = inner.split_ascii_whitespace();
        let x = SvgNumber::new(
            parts
                .next()
                .ok_or(ViewError::InvalidField)?
                .parse()
                .map_err(|_| ViewError::InvalidField)?,
        )?;
        let y = SvgNumber::new(
            parts
                .next()
                .ok_or(ViewError::InvalidField)?
                .parse()
                .map_err(|_| ViewError::InvalidField)?,
        )?;
        if parts.next().is_some() {
            return Err(ViewError::InvalidField);
        }
        Ok(Self { x, y })
    }
}

impl Field for Translate {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        Self::parse_str(&String::read(v, b)?)
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        self.to_string().write(b)
    }
}

/// Maximum byte length of an SVG path data string accepted by [`SvgPath::parse`].
pub const MAX_SVG_PATH_BYTES: usize = 65_536;

/// Validated SVG path data string for `<path d={@d}>`.
///
/// Accepts a bounded SVG 1.1 path-data grammar with finite floats: an ASCII
/// string starting with an `M` or `m` command, followed by drawing commands
/// (`L`, `H`, `V`, `C`, `S`, `Q`, `T`, `A`, `Z` and lowercase variants)
/// with the correct number of finite numeric arguments per command. Arc radii
/// must be nonnegative per SVG 1.1. Empty `""` path data is valid (disables
/// drawing), distinct from omitting `d` entirely with `None`.
///
/// ```
/// use dreamvm_liveview::SvgPath;
/// let p = SvgPath::parse("M 0 0 L 10 10 Z").unwrap();
/// assert_eq!(p.as_str(), "M 0 0 L 10 10 Z");
/// assert!(SvgPath::parse("").is_ok());
/// assert!(SvgPath::parse("L 0 0").is_err());
/// ```
///
/// Untyped strings cannot be placed in a `<path d={@d}>` attribute:
/// ```compile_fail
/// use dreamvm_liveview::{Assigns, heex};
/// #[derive(Assigns)]
/// struct Bad { line: String }
/// let _ = heex!(Bad, "<svg><path d={@line}/></svg>");
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvgPath(std::borrow::Cow<'static, str>);

/// Byte-offset diagnostic for SVG path parse failures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvgPathError {
    offset: usize,
    message: &'static str,
}

impl std::fmt::Display for SvgPathError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "invalid SVG path data at byte {}: {}",
            self.offset, self.message
        )
    }
}

impl SvgPathError {
    /// Byte offset where the error was detected.
    #[must_use]
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Short description of the parse failure.
    #[must_use]
    pub fn message(&self) -> &'static str {
        self.message
    }
}

impl std::error::Error for SvgPathError {}

impl SvgPath {
    /// Parse and validate an SVG path data string.
    ///
    /// Empty `""` is accepted (disables drawing per SVG 1.1 and SVG 2).
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidField`] for non-ASCII, malformed,
    /// or spec-violating path data.
    pub fn parse<'a>(text: impl Into<std::borrow::Cow<'a, str>>) -> Result<Self, ViewError> {
        let cow = text.into();
        validate_svg_path(&cow).map_err(|_| ViewError::InvalidField)?;
        Ok(Self(match cow {
            std::borrow::Cow::Borrowed(_) => std::borrow::Cow::Owned(cow.into_owned()),
            std::borrow::Cow::Owned(s) => std::borrow::Cow::Owned(s),
        }))
    }

    /// Parse with byte-offset diagnostics.
    ///
    /// # Errors
    /// Returns [`SvgPathError`] with the byte offset and reason on failure.
    pub fn parse_strict<'a>(
        text: impl Into<std::borrow::Cow<'a, str>>,
    ) -> Result<Self, SvgPathError> {
        let cow = text.into();
        validate_svg_path(&cow)?;
        Ok(Self(std::borrow::Cow::Owned(cow.into_owned())))
    }

    /// Borrow the validated path data.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for SvgPath {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::str::FromStr for SvgPath {
    type Err = SvgPathError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse_strict(s)
    }
}

impl TryFrom<String> for SvgPath {
    type Error = SvgPathError;

    fn try_from(s: String) -> Result<Self, Self::Error> {
        validate_svg_path(&s)?;
        Ok(Self(std::borrow::Cow::Owned(s)))
    }
}

impl Display for SvgPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Field for SvgPath {
    fn read(v: MapValueRef<'_>, b: &ProjectionBudget) -> Result<Self, ViewError> {
        b.nodes(1)?;
        let max_bytes = MAX_SVG_PATH_BYTES
            .min(b.limits.binary_bytes)
            .min(b.remaining_bytes());
        v.with_binary_bytes_bounded(max_bytes, |bytes| {
            b.bytes(bytes.len())?;
            let text = std::str::from_utf8(bytes).map_err(|_| ViewError::InvalidField)?;
            validate_svg_path(text).map_err(|_| ViewError::InvalidField)?;
            let mut path = String::new();
            path.try_reserve(text.len())
                .map_err(|_| ViewError::AllocationRefused)?;
            path.push_str(text);
            Ok(Self(std::borrow::Cow::Owned(path)))
        })?
        .ok_or(ViewError::InvalidField)?
    }
    fn write(&self, b: &ProjectionBudget) -> Result<Value, ViewError> {
        self.0.as_ref().to_owned().write(b)
    }
}

fn validate_svg_path(s: &str) -> Result<(), SvgPathError> {
    if s.is_empty() {
        return Ok(());
    }
    if s.len() > MAX_SVG_PATH_BYTES {
        return Err(SvgPathError {
            offset: 0,
            message: "exceeds maximum length",
        });
    }
    if let Some(pos) = s.bytes().position(|b| !b.is_ascii()) {
        return Err(SvgPathError {
            offset: pos,
            message: "non-ASCII content",
        });
    }
    let bytes = s.as_bytes();
    let mut pos = skip_wsp(bytes, 0);
    if pos >= bytes.len() {
        return Ok(());
    }
    if !matches!(bytes[pos], b'M' | b'm') {
        return Err(SvgPathError {
            offset: pos,
            message: "path must start with M or m",
        });
    }

    while pos < bytes.len() {
        pos = skip_wsp(bytes, pos);
        if pos >= bytes.len() {
            break;
        }
        let cmd = bytes[pos];
        let cmd_pos = pos;
        let arity = match cmd {
            b'M' | b'm' | b'L' | b'l' | b'T' | b't' => 2,
            b'H' | b'h' | b'V' | b'v' => 1,
            b'C' | b'c' => 6,
            b'S' | b's' | b'Q' | b'q' => 4,
            b'A' | b'a' => 7,
            b'Z' | b'z' => 0,
            _ => {
                return Err(SvgPathError {
                    offset: pos,
                    message: "unknown command",
                });
            }
        };
        pos += 1;
        if arity == 0 {
            continue;
        }
        let is_arc = matches!(cmd, b'A' | b'a');
        let mut parsed_one_group = false;
        loop {
            let saved = pos;
            pos = if parsed_one_group {
                skip_wsp_comma(bytes, pos)
            } else {
                skip_wsp(bytes, pos)
            };
            let mut ok = true;
            for i in 0..arity {
                if i > 0 {
                    pos = skip_wsp_comma(bytes, pos);
                }
                if is_arc && (i == 3 || i == 4) {
                    if pos >= bytes.len() || (bytes[pos] != b'0' && bytes[pos] != b'1') {
                        ok = false;
                        break;
                    }
                    pos += 1;
                } else if is_arc && (i == 0 || i == 1) {
                    let n = consume_svg_nonneg_number(bytes, pos);
                    if n == pos {
                        ok = false;
                        break;
                    }
                    pos = n;
                } else {
                    let n = consume_svg_number(bytes, pos);
                    if n == pos {
                        ok = false;
                        break;
                    }
                    pos = n;
                }
            }
            if !ok {
                if parsed_one_group {
                    pos = saved;
                    break;
                }
                return Err(SvgPathError {
                    offset: pos,
                    message: "wrong number of arguments",
                });
            }
            parsed_one_group = true;
            if pos >= bytes.len() || bytes[pos].is_ascii_alphabetic() {
                break;
            }
        }
        let _ = cmd_pos;
    }

    Ok(())
}

fn skip_wsp(bytes: &[u8], mut pos: usize) -> usize {
    while pos < bytes.len() && matches!(bytes[pos], b' ' | b'\t' | b'\r' | b'\n') {
        pos += 1;
    }
    pos
}

fn skip_wsp_comma(bytes: &[u8], mut pos: usize) -> usize {
    pos = skip_wsp(bytes, pos);
    if pos < bytes.len() && bytes[pos] == b',' {
        pos += 1;
        pos = skip_wsp(bytes, pos);
    }
    pos
}

fn consume_svg_number(bytes: &[u8], start: usize) -> usize {
    let mut pos = start;
    if pos < bytes.len() && matches!(bytes[pos], b'+' | b'-') {
        pos += 1;
    }
    consume_svg_unsigned(bytes, start, pos)
}

fn consume_svg_nonneg_number(bytes: &[u8], start: usize) -> usize {
    consume_svg_unsigned(bytes, start, start)
}

fn consume_svg_unsigned(bytes: &[u8], start: usize, mut pos: usize) -> usize {
    let int_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    let mut has_digits = pos > int_start;
    if pos < bytes.len() && bytes[pos] == b'.' {
        pos += 1;
        let frac_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        has_digits |= pos > frac_start;
    }
    if !has_digits {
        return start;
    }
    if pos < bytes.len() && matches!(bytes[pos], b'e' | b'E') {
        let exp_start = pos;
        pos += 1;
        if pos < bytes.len() && matches!(bytes[pos], b'+' | b'-') {
            pos += 1;
        }
        let exp_digit_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == exp_digit_start {
            pos = exp_start;
        }
    }
    let text = core::str::from_utf8(&bytes[start..pos]).unwrap_or("");
    if text.parse::<f64>().is_ok_and(f64::is_finite) {
        pos
    } else {
        start
    }
}

fn attribute_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b':'))
}

fn text_attribute_name(name: &str) -> bool {
    attribute_name(name)
        && (name.eq_ignore_ascii_case("id")
            || name.eq_ignore_ascii_case("class")
            || name.eq_ignore_ascii_case("title")
            || name.eq_ignore_ascii_case("name")
            || name.eq_ignore_ascii_case("value")
            || name.eq_ignore_ascii_case("datetime")
            || name.get(..5).is_some_and(|p| {
                p.eq_ignore_ascii_case("aria-") || p.eq_ignore_ascii_case("data-")
            })
            || name
                .get(..10)
                .is_some_and(|p| p.eq_ignore_ascii_case("phx-value-")))
}

fn attribute(value: &str, name: &'static str, b: &ProjectionBudget) -> Result<Dynamic, ViewError> {
    escape_context(value, Some(name), b).map(Dynamic::text)
}

/// Scalar quoted-attribute vocabulary. Custom closed enums may lend static text.
pub trait AttributeText: Field {
    /// Borrow textual data where possible; scalar formatting is bounded.
    fn attribute_text(&self) -> std::borrow::Cow<'_, str>;

    /// Validate that `self` is representable as a quoted HTML attribute before formatting.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidField`] when a scalar value (such as non-finite `f64`)
    /// is outside the permitted HTML attribute domain.
    fn validate_attribute_text(&self) -> Result<(), ViewError> {
        Ok(())
    }
}

impl AttributeText for String {
    fn attribute_text(&self) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(self)
    }
}

impl AttributeText for bool {
    fn attribute_text(&self) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Borrowed(if *self { "true" } else { "false" })
    }
}

macro_rules! impl_numeric_attribute_text {
    ($($ty:ty),* $(,)?) => {
        $(
            impl AttributeText for $ty {
                fn attribute_text(&self) -> std::borrow::Cow<'_, str> {
                    std::borrow::Cow::Owned(self.to_string())
                }
            }
        )*
    };
}

impl_numeric_attribute_text!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

impl AttributeText for f64 {
    fn attribute_text(&self) -> std::borrow::Cow<'_, str> {
        std::borrow::Cow::Owned(self.to_string())
    }

    fn validate_attribute_text(&self) -> Result<(), ViewError> {
        if self.is_finite() {
            Ok(())
        } else {
            Err(ViewError::InvalidField)
        }
    }
}

/// Plain quoted attributes are encoded into one admitted allocation.
///
/// # Errors
/// Returns [`ViewError::InvalidField`] for an unsupported attribute name or non-finite float,
/// [`ViewError::LimitExceeded`] before final encoded bytes exceed a phase/binary cap, or
/// [`ViewError::AllocationRefused`].
#[doc(hidden)]
pub fn attribute_text<T: AttributeText>(
    v: &T,
    name: &'static str,
    b: &ProjectionBudget,
) -> Result<Dynamic, ViewError> {
    if !text_attribute_name(name) {
        return Err(ViewError::InvalidField);
    }
    v.validate_attribute_text()?;
    let text = v.attribute_text();
    if let std::borrow::Cow::Owned(ref text) = text {
        b.bytes(text.len())?;
    }
    attribute(&text, name, b)
}

const BOOLEAN_ATTRIBUTES: &[&str] = &[
    "disabled",
    "checked",
    "selected",
    "required",
    "multiple",
    "readonly",
    "autofocus",
    "hidden",
    "open",
    "reversed",
    "novalidate",
    "formnovalidate",
    "allowfullscreen",
    "async",
    "autoplay",
    "controls",
    "default",
    "defer",
    "inert",
    "ismap",
    "itemscope",
    "loop",
    "muted",
    "nomodule",
    "playsinline",
];

/// Presence/omission for an allowlisted HTML boolean attribute.
///
/// # Errors
/// Returns [`ViewError::InvalidField`] for an unsupported name, or [`ViewError::LimitExceeded`] if the complete
/// presence attribute cannot fit the phase.
#[doc(hidden)]
pub fn attribute_boolean(
    v: &bool,
    name: &'static str,
    b: &ProjectionBudget,
) -> Result<Dynamic, ViewError> {
    if !attribute_name(name)
        || !BOOLEAN_ATTRIBUTES
            .iter()
            .any(|allowed| name.eq_ignore_ascii_case(allowed))
    {
        return Err(ViewError::InvalidField);
    }
    b.nodes(1)?;
    if *v {
        let total_len = name.len() + 1;
        if total_len > b.limits.binary_bytes {
            return Err(ViewError::LimitExceeded);
        }
        b.bytes(total_len)?;
        if total_len <= 23 {
            let mut buf = [0u8; 23];
            buf[0] = b' ';
            buf[1..total_len].copy_from_slice(name.as_bytes());
            Ok(Dynamic(crate::render::DynamicValue::InlineAscii {
                buf,
                len: total_len as u8,
            }))
        } else {
            Ok(Dynamic::text(format!(" {name}")))
        }
    } else {
        Ok(Dynamic::empty())
    }
}

/// Validated same-origin destination followed by HTML escaping.
///
/// # Errors
/// Returns [`ViewError::InvalidField`] outside href/action, or [`ViewError::LimitExceeded`]/[`ViewError::AllocationRefused`]
/// before constructing an oversized contextual binary.
#[doc(hidden)]
pub fn attribute_route(
    v: &InternalRoute,
    name: &'static str,
    b: &ProjectionBudget,
) -> Result<Dynamic, ViewError> {
    if !name.eq_ignore_ascii_case("href") && !name.eq_ignore_ascii_case("action") {
        return Err(ViewError::InvalidField);
    }
    attribute(v.as_str(), name, b)
}

/// Finite numeric SVG geometry attribute vocabulary (`x`, `y`, `width`, `height`, `r`, etc.).
pub trait AttributeNumber: Field {
    /// Validate and format as a finite SVG numeric literal.
    ///
    /// # Errors
    /// Returns [`ViewError::InvalidField`] for non-finite values (`NaN` or infinities).
    fn attribute_number(&self) -> Result<std::borrow::Cow<'_, str>, ViewError>;
}

impl AttributeNumber for SvgNumber {
    fn attribute_number(&self) -> Result<std::borrow::Cow<'_, str>, ViewError> {
        Ok(std::borrow::Cow::Owned(self.to_string()))
    }
}

impl AttributeNumber for f64 {
    fn attribute_number(&self) -> Result<std::borrow::Cow<'_, str>, ViewError> {
        if self.is_finite() {
            Ok(std::borrow::Cow::Owned(self.to_string()))
        } else {
            Err(ViewError::InvalidField)
        }
    }
}

macro_rules! impl_int_attribute_number {
    ($($ty:ty),* $(,)?) => {
        $(
            impl AttributeNumber for $ty {
                fn attribute_number(&self) -> Result<std::borrow::Cow<'_, str>, ViewError> {
                    Ok(std::borrow::Cow::Owned(self.to_string()))
                }
            }
        )*
    };
}

impl_int_attribute_number!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

/// Canonical finite SVG geometry.
///
/// # Errors
/// Returns [`ViewError::InvalidField`] for an unsupported geometry attribute or non-finite value, or
/// [`ViewError::LimitExceeded`]/[`ViewError::AllocationRefused`] before constructing the encoded attribute.
#[doc(hidden)]
pub fn attribute_number<T: AttributeNumber>(
    v: &T,
    name: &'static str,
    b: &ProjectionBudget,
) -> Result<Dynamic, ViewError> {
    if !matches!(
        name,
        "x" | "y"
            | "x1"
            | "y1"
            | "x2"
            | "y2"
            | "width"
            | "height"
            | "cx"
            | "cy"
            | "r"
            | "rx"
            | "ry"
    ) {
        return Err(ViewError::InvalidField);
    }
    let text = v.attribute_number()?;
    if let std::borrow::Cow::Owned(ref text) = text {
        b.bytes(text.len())?;
    }
    attribute(&text, name, b)
}

/// Canonical SVG viewBox.
///
/// # Errors
/// Returns [`ViewError::InvalidField`] for a name other than viewBox, or
/// [`ViewError::LimitExceeded`]/[`ViewError::AllocationRefused`] before constructing the encoded attribute.
#[doc(hidden)]
pub fn attribute_view_box(
    v: &ViewBox,
    name: &'static str,
    b: &ProjectionBudget,
) -> Result<Dynamic, ViewError> {
    if name != "viewBox" {
        return Err(ViewError::InvalidField);
    }
    attribute(&v.to_string(), name, b)
}

/// Canonical SVG translation.
///
/// # Errors
/// Returns [`ViewError::InvalidField`] for a name other than transform, or
/// [`ViewError::LimitExceeded`]/[`ViewError::AllocationRefused`] before constructing the encoded attribute.
#[doc(hidden)]
pub fn attribute_translate(
    v: &Translate,
    name: &'static str,
    b: &ProjectionBudget,
) -> Result<Dynamic, ViewError> {
    if name != "transform" {
        return Err(ViewError::InvalidField);
    }
    attribute(&v.to_string(), name, b)
}

/// Validated SVG path data attribute (`d` on `<path>` only).
///
/// # Errors
/// Returns [`ViewError::InvalidField`] for a name other than `d`, or
/// [`ViewError::LimitExceeded`]/[`ViewError::AllocationRefused`] before
/// constructing the encoded attribute.
#[doc(hidden)]
pub fn attribute_svg_path(
    v: &SvgPath,
    name: &'static str,
    b: &ProjectionBudget,
) -> Result<Dynamic, ViewError> {
    if name != "d" {
        return Err(ViewError::InvalidField);
    }
    attribute(v.as_str(), name, b)
}

#[cfg(test)]
mod svg_path_tests {
    use super::*;
    use crate::Limits;
    use dreamvm::__private::core_bif::RegionOwnerBifExt;
    use dreamvm::__private::core_heap::RegionOwner;
    use dreamvm::__private::core_heap::binary::alloc_binary_raw;
    use dreamvm::__private::core_word::AtomTable;

    #[test]
    fn svg_path_field_caps_binary_before_utf8_validation() {
        let atoms = AtomTable::with_bootstrap();
        let max = MAX_SVG_PATH_BYTES;
        let mut path = vec![b' '; max];
        path[..4].copy_from_slice(b"M0 0");
        let mut oversized = path.clone();
        oversized.push(b' ');
        let invalid = vec![0xff; max + 1];
        for (bytes, result) in [
            (&path, Ok(max)),
            (&oversized, Err(ViewError::LimitExceeded)),
            (&invalid, Err(ViewError::LimitExceeded)),
        ] {
            let mut owner = RegionOwner::with_capacity(128, 16);
            let (raw, overflow) = owner
                .with_bif_ctx(|ctx| alloc_binary_raw(&mut ctx.heap, bytes))
                .unwrap();
            let value = MapValueRef {
                spaces: [&owner.young[..owner.young_top], &[], &[], &[]],
                overflow: overflow
                    .as_ref()
                    .map_or(&[], |scratch| scratch.words.as_slice()),
                bins: &owner.bins,
                atoms: &atoms,
                raw,
            };
            let b = ProjectionBudget::new(Limits {
                binary_bytes: max + 1,
                ..Limits::default()
            });
            assert_eq!(
                SvgPath::read(value, &b).map(|path| path.as_str().len()),
                result
            );
        }
    }

    #[test]
    fn svg_path_accepts_whitespace_only() {
        assert_eq!(SvgPath::parse("   ").unwrap().as_str(), "   ");
    }

    #[test]
    fn svg_path_reports_first_non_ascii_byte() {
        let path = "M0 0L\u{e9}";
        assert_eq!(SvgPath::parse_strict(path).unwrap_err().offset(), 5);
    }
}
