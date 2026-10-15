//! Text slots escape HTML by default. Static template markup remains literal.
use std::fmt::Display;

/// Format one text slot, escaping characters with HTML significance.
pub fn escaped(value: &impl Display) -> String {
    let text = value.to_string();
    let mut result = String::with_capacity(text.len());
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
