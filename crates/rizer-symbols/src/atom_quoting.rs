//! Erlang atom-quoting predicate and source-form printer.
//!
//! Whether a given atom name can be rendered as a bare (unquoted) atom in
//! Erlang source -- and, when not, how to escape it inside the
//! single-quoted form -- is a decision multiple rizer crates have to
//! agree on. Per ADR 0004 (identity types live once), the canonical
//! source-form rules live here alongside [`crate::Atom`] itself.
//!
//! The rules are documented at OTP source:
//! `lib/stdlib/src/erl_scan.erl::reserved_word/1` is the canonical
//! reserved-keyword set; `erl_scan`'s lexer rules govern the bare-atom
//! continuation alphabet. This module mirrors both.

/// Returns `true` if the atom name `s` can be rendered as a bare
/// (unquoted) atom in Erlang source.
///
/// A bare atom:
/// - is non-empty,
/// - starts with a lowercase ASCII letter (`a`-`z`),
/// - continues with ASCII alphanumerics, `_`, or `@`,
/// - is not a reserved keyword per [`is_reserved_word`].
///
/// Atom names that fail any of these conditions must be quoted with
/// single-quotes when emitted as source.
pub fn is_bare_atom_name(s: &str) -> bool {
    if s.is_empty() || is_reserved_word(s) {
        return false;
    }
    let mut chars = s.chars();
    match chars.next() {
        Some(c) if c.is_ascii_lowercase() => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@')
}

/// Returns `true` if `s` is one of Erlang's reserved keywords (which
/// must be quoted when used as an atom literal).
///
/// The canonical set is `lib/stdlib/src/erl_scan.erl::f_reserved_word/1`
/// plus the feature-flag keyword `maybe` (enabled by the `maybe_expr`
/// feature in OTP 25+ and reserved on the toolchains rizer pins).
/// Twenty-eight words total.
pub fn is_reserved_word(s: &str) -> bool {
    matches!(
        s,
        "after"
            | "and"
            | "andalso"
            | "band"
            | "begin"
            | "bnot"
            | "bor"
            | "bsl"
            | "bsr"
            | "bxor"
            | "case"
            | "catch"
            | "cond"
            | "div"
            | "end"
            | "fun"
            | "if"
            | "let"
            | "maybe"
            | "not"
            | "of"
            | "or"
            | "orelse"
            | "receive"
            | "rem"
            | "try"
            | "when"
            | "xor"
    )
}

/// Append `name` to `out` in source-level Erlang form: bare if safe per
/// [`is_bare_atom_name`], otherwise single-quoted with the standard
/// escape sequences (`\\`, `\'`, `\n`, `\r`, `\t`, plus `\x{HH}` for
/// other control characters below 0x20).
///
/// This is the canonical source-form atom printer for the rizer
/// ecosystem. Callers writing to a non-`String` writer can compose
/// [`is_bare_atom_name`] with their own escape loop; the body of this
/// function shows the canonical escape set.
pub fn push_atom_name(out: &mut String, name: &str) {
    if is_bare_atom_name(name) {
        out.push_str(name);
        return;
    }
    out.push('\'');
    for c in name.chars() {
        match c {
            '\'' => out.push_str("\\'"),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                use std::fmt::Write as _;
                let _ = write!(out, "\\x{{{:x}}}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('\'');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bare_lowercase_alnum_is_bare() {
        assert!(is_bare_atom_name("foo"));
        assert!(is_bare_atom_name("foo_bar"));
        assert!(is_bare_atom_name("foo@bar"));
        assert!(is_bare_atom_name("a1"));
    }

    #[test]
    fn empty_is_not_bare() {
        assert!(!is_bare_atom_name(""));
    }

    #[test]
    fn uppercase_first_is_not_bare() {
        assert!(!is_bare_atom_name("Foo"));
        assert!(!is_bare_atom_name("FOO"));
    }

    #[test]
    fn digit_first_is_not_bare() {
        assert!(!is_bare_atom_name("1abc"));
    }

    #[test]
    fn non_ascii_letters_are_not_bare() {
        // Greek alpha, Cyrillic letters, etc. -- must be quoted in
        // Erlang source per erl_scan rules.
        assert!(!is_bare_atom_name("\u{03b1}foo"));
        assert!(!is_bare_atom_name("foo\u{00e9}"));
    }

    #[test]
    fn special_chars_are_not_bare() {
        assert!(!is_bare_atom_name("foo bar"));
        assert!(!is_bare_atom_name("foo-bar"));
        assert!(!is_bare_atom_name("foo'bar"));
    }

    #[test]
    fn reserved_keywords_are_not_bare() {
        for kw in [
            "after", "and", "andalso", "band", "begin", "bnot", "bor", "bsl", "bsr", "bxor",
            "case", "catch", "cond", "div", "end", "fun", "if", "let", "maybe", "not", "of", "or",
            "orelse", "receive", "rem", "try", "when", "xor",
        ] {
            assert!(!is_bare_atom_name(kw), "expected `{kw}` to require quoting");
            assert!(is_reserved_word(kw));
        }
    }

    #[test]
    fn non_keyword_lookalikes_are_bare() {
        // Substrings of keywords are fine.
        assert!(is_bare_atom_name("after_thought"));
        assert!(is_bare_atom_name("or1"));
    }

    #[test]
    fn push_bare_atom_writes_unquoted() {
        let mut s = String::new();
        push_atom_name(&mut s, "foo");
        assert_eq!(s, "foo");
    }

    #[test]
    fn push_quoted_atom_writes_quotes_and_escapes() {
        let mut s = String::new();
        push_atom_name(&mut s, "foo bar");
        assert_eq!(s, "'foo bar'");
    }

    #[test]
    fn push_atom_escapes_special_chars() {
        let mut s = String::new();
        push_atom_name(&mut s, "a'b\\c\nd\re\tf");
        assert_eq!(s, "'a\\'b\\\\c\\nd\\re\\tf'");
    }

    #[test]
    fn push_atom_escapes_low_control_chars() {
        let mut s = String::new();
        push_atom_name(&mut s, "a\x01b");
        assert_eq!(s, "'a\\x{1}b'");
    }

    #[test]
    fn push_reserved_keyword_writes_quotes() {
        let mut s = String::new();
        push_atom_name(&mut s, "case");
        assert_eq!(s, "'case'");
    }

    #[test]
    fn push_empty_atom_writes_empty_quotes() {
        let mut s = String::new();
        push_atom_name(&mut s, "");
        assert_eq!(s, "''");
    }
}
