//! Atom rendering per dialect.

use std::fmt;

use erly_symbols::{Atom, write_atom_name};

use crate::dialect::Dialect;

/// Render `atom` in `dialect` into `f`.
pub(crate) fn fmt_atom(f: &mut fmt::Formatter<'_>, dialect: Dialect, atom: &Atom) -> fmt::Result {
    match dialect {
        Dialect::Erlang | Dialect::Gleam => {
            // Erlang canonical quoting rules. Gleam has no widely-established
            // atom display convention; Erlang form is the v0.1 fallback per
            // ADR 0021.
            write_atom_name(f, atom.as_str())
        }
        Dialect::Elixir => {
            // `nil`, `true`, and `false` render bare -- no colon prefix.
            // Elixir's Inspect.Atom delegates to Macro.inspect_atom(:literal, atom),
            // which special-cases `is_nil(atom) or is_boolean(atom)` and returns
            // `Atom.to_string/1` directly without prepending `:`.
            // Source: elixir/lib/macro.ex:2515-2516.
            // All other atoms use the standard `:name` form; names that are
            // not bare-safe Elixir identifiers use the quoted `:"name"` form
            // with Elixir's own escape rules.
            match atom.as_str() {
                "nil" | "true" | "false" => f.write_str(atom.as_str()),
                _ => {
                    f.write_str(":")?;
                    let name = atom.as_str();
                    if is_bare_elixir_atom(name) {
                        f.write_str(name)
                    } else {
                        f.write_str("\"")?;
                        write_elixir_escaped(f, name)?;
                        f.write_str("\"")
                    }
                }
            }
        }
    }
}

/// Whether `name` can follow the `:` prefix bare in Elixir source.
///
/// ASCII identifier characters only, with the optional trailing `?` or `!`
/// Elixir admits on atoms. Anything else (control characters, spaces,
/// `@`, which is Erlang-bare but Elixir's attribute sigil, or leading
/// uppercase) takes the quoted form. Quoting is always valid Elixir, so
/// the conservative predicate never changes identity; it only decides
/// between the bare and quoted spellings.
fn is_bare_elixir_atom(name: &str) -> bool {
    let mut chars = name.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c == '_' => {}
        _ => return false,
    }
    let body = chars.as_str();
    let body = body.strip_suffix(['?', '!']).unwrap_or(body);
    body.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Write a function name in Elixir remote-call position
/// (`Module.name/arity`).
///
/// Per `Macro.inspect_atom(:remote_call, ..)` (elixir/lib/macro.ex:2559),
/// identifier names render bare; names Elixir classifies as aliases or
/// not-callable render in plain double quotes; anything else renders
/// escaped inside double quotes. The conservative port quotes with
/// escapes wherever classification is uncertain, which is always valid
/// Elixir and preserves the atom's identity.
pub(crate) fn write_elixir_function_name(f: &mut fmt::Formatter<'_>, name: &str) -> fmt::Result {
    if is_bare_elixir_atom(name) {
        return f.write_str(name);
    }
    let alias_like = {
        let mut chars = name.chars();
        match chars.next() {
            Some(c) if c.is_ascii_uppercase() => {
                let body = chars.as_str();
                let body = body.strip_suffix(['?', '!']).unwrap_or(body);
                body.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
            }
            _ => false,
        }
    };
    if alias_like {
        // Alias-shaped names render unescaped inside plain double quotes
        // (Elixir's `not_callable` / `alias` branch, macro.ex:2567-2569).
        write!(f, "\"{name}\"")
    } else {
        f.write_str("\"")?;
        write_elixir_escaped(f, name)?;
        f.write_str("\"")
    }
}

/// Write `s` escaped for the inside of an Elixir double-quoted literal.
///
/// Erlang's `\001`-style octal escapes re-parse in Elixir as `0` followed
/// by the decimal digits, changing the atom's bytes, so the Erlang writer
/// is never used for Elixir names. Escapes follow
/// `Code.Identifier.escape` (elixir/lib/code/identifier.ex:89-161) with
/// one deliberate widening: a scalar at U+0080 or above spells `\uHHHH`
/// rather than `\xHH`, which Elixir rejects as invalid UTF-8 (and which
/// has no braced form at all). `\uHHHH` reparses to the same scalar.
pub(crate) fn write_elixir_escaped(f: &mut fmt::Formatter<'_>, s: &str) -> fmt::Result {
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        // The quote delimiter, then the interpolation opener, come
        // before per-character handling (identifier.ex:89-95).
        if c == '"' {
            f.write_str("\\\"")?;
            continue;
        }
        if c == '#' && chars.peek() == Some(&'{') {
            f.write_str("\\#{")?;
            chars.next();
            continue;
        }
        match c {
            '\u{00}' => f.write_str("\\0")?,
            '\u{07}' => f.write_str("\\a")?,
            '\u{08}' => f.write_str("\\b")?,
            '\u{7F}' => f.write_str("\\d")?,
            '\u{1B}' => f.write_str("\\e")?,
            '\u{0C}' => f.write_str("\\f")?,
            '\n' => f.write_str("\\n")?,
            '\r' => f.write_str("\\r")?,
            '\t' => f.write_str("\\t")?,
            '\u{0B}' => f.write_str("\\v")?,
            '\\' => f.write_str("\\\\")?,
            c if is_confusing_unicode(c) => write!(f, "\\u{:04X}", c as u32)?,
            c if is_printable_elixir(c) => write!(f, "{c}")?,
            // Below U+0080 a `\\xHH` escape is a single ASCII byte and
            // reparses exactly. At U+0080 and above Elixir rejects the
            // byte form as invalid UTF-8 and has no braced form, so the
            // scalar takes the `\\uHHHH` spelling.
            c if (c as u32) < 0x80 => write!(f, "\\x{:02X}", c as u32)?,
            c => write!(f, "\\u{:04X}", c as u32)?,
        }
    }
    Ok(())
}

/// Characters Elixir displays as `\uXXXX` because they are invisible or
/// bidirectionally confusing (identifier.ex:116-140).
fn is_confusing_unicode(c: char) -> bool {
    matches!(c as u32,
        0xFEFF
        | 0x061C
        | 0x200C
        | 0x200D
        | 0x034F
        | 0x00A0
        | 0x200B
        | 0x2060
        | 0x2028
        | 0x2029
        | 0x205F
        | 0x2061..=0x2064
        | 0x200E | 0x200F
        | 0x202A..=0x202E
        | 0x2066..=0x2069
        | 0xFFF9..=0xFFFC
        | 0x2000..=0x200A
    )
}

/// Characters Elixir emits verbatim (identifier.ex:145-151).
fn is_printable_elixir(c: char) -> bool {
    let c = c as u32;
    (0x20..=0x7E).contains(&c)
        || (0xA0..=0xD7FF).contains(&c)
        || (0xE000..=0xFFFD).contains(&c)
        || (0x10000..=0x10FFFF).contains(&c)
}
