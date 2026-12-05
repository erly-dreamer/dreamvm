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
    let bytes = source.as_bytes();
    if !source.starts_with('/')
        || source.starts_with("//")
        || source.len() > MAX_ROUTE_BYTES
        || bytes
            .iter()
            .any(|b| b.is_ascii_control() || *b == b'\\' || *b == b' ')
    {
        return Err(ViewError::InvalidRoute);
    }
    let mut i = 0;
    let mut in_path = true;
    while i < bytes.len() {
        if matches!(bytes[i], b'?' | b'#') {
            in_path = false;
        }
        if bytes[i] == b'%' {
            let Some(hex) = bytes.get(i + 1..i + 3) else {
                return Err(ViewError::InvalidRoute);
            };
            let digit = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            };
            let Some(value) = digit(hex[0]).zip(digit(hex[1])).map(|(a, b)| a * 16 + b) else {
                return Err(ViewError::InvalidRoute);
            };
            if value.is_ascii_control() || (in_path && matches!(value, b'\\' | b'/')) {
                return Err(ViewError::InvalidRoute);
            }
            i += 2;
        }
        i += 1;
    }
    Ok(())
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
