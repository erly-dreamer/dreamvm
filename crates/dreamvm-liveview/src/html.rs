//! HTML rendering for dynamic template slots.
//!
//! Escape-by-default is the `Phoenix.HTML.Safe` equivalent: every value a
//! template slot produces is escaped unless wrapped in [`Raw`].

use std::fmt::Write;

/// A value renderable into a template's dynamic slot.
///
/// Implementations must escape their own output (the provided
/// [`escape_into`] covers text). [`Raw`] is the explicit opt-out.
pub trait ToHtml {
    /// Append this value's HTML rendering to `out`. Implementations are
    /// responsible for escaping their own output (the provided
    /// [`escape_into`] covers text); [`Raw`] is the explicit opt-out.
    fn to_html(&self, out: &mut String);
}

/// Escape `text` into `out` using the five HTML significant characters,
/// matching `Phoenix.HTML.Engine.html_escape/1` output for text content.
pub fn escape_into(text: &str, out: &mut String) {
    let escaped_len = text.len()
        + text
            .bytes()
            .filter_map(html_escape)
            .map(|escaped| escaped.len() - 1)
            .sum::<usize>();
    out.reserve(escaped_len);

    let mut unescaped_start = 0;
    for (index, byte) in text.bytes().enumerate() {
        let Some(escaped) = html_escape(byte) else {
            continue;
        };
        out.push_str(&text[unescaped_start..index]);
        out.push_str(escaped);
        unescaped_start = index + 1;
    }
    out.push_str(&text[unescaped_start..]);
}

fn html_escape(byte: u8) -> Option<&'static str> {
    match byte {
        b'&' => Some("&amp;"),
        b'<' => Some("&lt;"),
        b'>' => Some("&gt;"),
        b'"' => Some("&quot;"),
        b'\'' => Some("&#39;"),
        _ => None,
    }
}

/// Pre-escaped HTML. The template inserts the inner string verbatim.
pub struct Raw<T: AsRef<str>>(pub T);

impl<T: AsRef<str>> ToHtml for Raw<T> {
    fn to_html(&self, out: &mut String) {
        out.push_str(self.0.as_ref());
    }
}

impl ToHtml for str {
    fn to_html(&self, out: &mut String) {
        escape_into(self, out);
    }
}

impl ToHtml for String {
    fn to_html(&self, out: &mut String) {
        escape_into(self, out);
    }
}

impl ToHtml for bool {
    fn to_html(&self, out: &mut String) {
        out.push_str(if *self { "true" } else { "false" });
    }
}

macro_rules! display_to_html {
    ($($t:ty),*) => {$(
        impl ToHtml for $t {
            fn to_html(&self, out: &mut String) {
                // Numeric Display output contains no HTML-significant bytes.
                let _ = write!(out, "{self}");
            }
        }
    )*};
}

display_to_html!(
    i8, i16, i32, i64, i128, u8, u16, u32, u64, u128, isize, usize, f32, f64
);

impl<T: ToHtml + ?Sized> ToHtml for &T {
    fn to_html(&self, out: &mut String) {
        (**self).to_html(out);
    }
}

/// Render one slot value to an owned string. Called by `heex!`-generated
/// slot functions.
pub fn render_slot<T: ToHtml + ?Sized>(value: &T) -> String {
    let mut out = String::new();
    value.to_html(&mut out);
    out
}
