//! Erlang atom-quoting predicate and source-form printer.
//!
//! Whether a given atom name can be rendered as a bare (unquoted) atom
//! in Erlang source, and when not, how to escape it inside the
//! single-quoted form. The rules mirror OTP's `erl_scan` lexer:
//! `lib/stdlib/src/erl_scan.erl::reserved_word/1` is the canonical
//! reserved-keyword set; `erl_scan`'s lexer rules govern the bare-atom
//! continuation alphabet.

use alloc::borrow::Cow;
use alloc::string::String;

/// Returns `true` if the atom name `s` can be rendered as a bare
/// (unquoted) atom in Erlang source.
///
/// A bare atom:
/// - is non-empty,
/// - starts with a lowercase ASCII letter (`a`-`z`) or a Latin-1
///   lowercase supplement character in U+00DF (`ß`) through U+00FF (`ÿ`),
///   excluding U+00F7 (`÷`),
/// - continues with ASCII alphanumerics, `_`, `@`, or any character in
///   the Latin-1 lowercase supplement range (U+00DF..=U+00FF, minus `÷`)
///   OR the Latin-1 uppercase supplement range (U+00C0..=U+00DE, minus `×`),
/// - is not a reserved keyword per [`is_reserved_word`].
///
/// The Latin-1 supplement ranges match OTP's `erl_scan` rules:
/// `erl_scan.erl:638` starts atoms with U+00DF..=U+00FF (minus `÷`);
/// `erl_scan.erl:640` starts variables (not atoms) with U+00C0..=U+00DE
/// (minus `×`); `erl_scan.erl:836-839` (`scan_name`) accepts BOTH ranges
/// as continuation characters for both atoms and variables.
///
/// Atom names that fail any of these conditions must be quoted with
/// single-quotes when emitted as source.
pub fn is_bare_atom_name(s: &str) -> bool {
    let mut chars = s.chars();
    match chars.next() {
        // An empty name has no start character, so it is never bare.
        Some(c) if is_atom_start_char(c) => {}
        _ => return false,
    }
    // The keyword check runs last: every reserved word is lowercase ASCII
    // and so passes the alphabet check, but most non-bare names fail the
    // alphabet check first and never reach the keyword comparison.
    chars.all(is_atom_continuation_char) && !is_reserved_word(s)
}

#[inline]
fn is_atom_start_char(c: char) -> bool {
    c.is_ascii_lowercase() || is_latin1_atom_start_char(c)
}

#[inline]
fn is_atom_continuation_char(c: char) -> bool {
    c.is_ascii_alphanumeric()
        || c == '_'
        || c == '@'
        || is_latin1_atom_start_char(c)
        || is_latin1_uppercase_supplement_char(c)
}

/// Returns `true` for Latin-1 lowercase supplement characters that OTP's
/// `erl_scan` accepts as bare-atom START and CONTINUATION characters:
/// U+00DF (`ß`) through U+00FF (`ÿ`), excluding U+00F7 (`÷`).
///
/// Reference: `erl_scan.erl:638` (atom start), `erl_scan.erl:836`
/// (scan_name continuation).
#[inline]
fn is_latin1_atom_start_char(c: char) -> bool {
    ('\u{00df}'..='\u{00ff}').contains(&c) && c != '\u{00f7}'
}

/// Returns `true` for Latin-1 uppercase supplement characters that OTP's
/// `erl_scan` accepts as bare-atom (and variable) CONTINUATION characters
/// only: U+00C0 (`À`) through U+00DE (`Þ`), excluding U+00D7 (`×`).
///
/// These characters START variables (not atoms) per `erl_scan.erl:640`,
/// but `scan_name` (erl_scan.erl:838) accepts them in every non-first
/// position for both atoms and variables.
#[inline]
fn is_latin1_uppercase_supplement_char(c: char) -> bool {
    ('\u{00c0}'..='\u{00de}').contains(&c) && c != '\u{00d7}'
}

/// Returns `true` if `s` is one of Erlang's reserved keywords (which
/// must be quoted when used as an atom literal).
///
/// The canonical set is `lib/stdlib/src/erl_scan.erl::reserved_word/1`,
/// which calls `f_reserved_word/1` (27 static words) and then checks
/// `erl_features:keywords()` for feature-flag keywords. On the toolchains
/// erly pins (OTP 27+, where `maybe_expr` is approved and enabled by
/// default), `reserved_word/1` includes `maybe` and `else` from
/// `maybe_expr`. Twenty-nine words total.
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
            | "else"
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
/// escape sequences (`\\`, `\'`, `\n`, `\r`, `\t`, `\v`, `\b`, `\f`,
/// `\e`, `\d`, plus OTP-compatible 3-digit octal `\NNN` for other control
/// characters below 0x20 and the C1 range 0x80..=0x9F).
///
/// The octal form matches OTP's `io_lib:write_atom` output
/// (`io_lib.erl:1118-1124`), so erly-emitted atoms round-trip through
/// `erl_scan` without modification.
///
/// This is the canonical source-form atom printer for the erly ecosystem.
/// Callers writing to a [`core::fmt::Formatter`] or other [`core::fmt::Write`]
/// implementor can use [`write_atom_name`] directly to avoid an intermediate
/// `String` allocation.
pub fn push_atom_name(out: &mut String, name: &str) {
    // String: fmt::Write is infallible -- the expect is an invariant, not a
    // user-visible failure path.
    write_atom_name(out, name).expect("writing to String is infallible");
}

/// Write `name` to any [`core::fmt::Write`] implementor in source-level Erlang
/// form: bare if safe per [`is_bare_atom_name`], otherwise single-quoted with
/// the standard escape sequences. Propagates `fmt::Error` from the writer.
///
/// [`push_atom_name`] is the convenience wrapper for `&mut String` callers.
/// `Mfa::Display` and `Ref::Display` use this function directly to avoid an
/// intermediate `String` allocation.
pub fn write_atom_name<W: core::fmt::Write>(out: &mut W, name: &str) -> core::fmt::Result {
    if is_bare_atom_name(name) {
        out.write_str(name)?;
        return Ok(());
    }
    out.write_char('\'')?;
    for c in name.chars() {
        write_escaped_atom_char(out, c)?;
    }
    out.write_char('\'')?;
    Ok(())
}

/// Write atom-name `parts`, joined by `separator`, to any
/// [`core::fmt::Write`] implementor in source-level Erlang form.
///
/// This is the segmented counterpart to [`write_atom_name`]. It applies the
/// bare-name and escaping rules to the complete joined name while streaming
/// each part directly to `out`, avoiding an intermediate joined `String`.
/// An empty `parts` slice writes the empty atom `''`.
pub fn write_joined_atom_name<W, S>(out: &mut W, parts: &[S], separator: char) -> core::fmt::Result
where
    W: core::fmt::Write,
    S: AsRef<str>,
{
    let bare = is_bare_joined_atom_name(parts, separator);
    if !bare {
        out.write_char('\'')?;
    }
    for (index, part) in parts.iter().enumerate() {
        if index != 0 {
            if bare {
                out.write_char(separator)?;
            } else {
                write_escaped_atom_char(out, separator)?;
            }
        }
        if bare {
            out.write_str(part.as_ref())?;
        } else {
            for c in part.as_ref().chars() {
                write_escaped_atom_char(out, c)?;
            }
        }
    }
    if !bare {
        out.write_char('\'')?;
    }
    Ok(())
}

fn is_bare_joined_atom_name<S: AsRef<str>>(parts: &[S], separator: char) -> bool {
    if is_reserved_joined_atom_name(parts, separator) {
        return false;
    }

    let mut at_start = true;
    for (index, part) in parts.iter().enumerate() {
        if index != 0 {
            if at_start {
                if !is_atom_start_char(separator) {
                    return false;
                }
                at_start = false;
            } else if !is_atom_continuation_char(separator) {
                return false;
            }
        }
        for c in part.as_ref().chars() {
            if at_start {
                if !is_atom_start_char(c) {
                    return false;
                }
                at_start = false;
            } else if !is_atom_continuation_char(c) {
                return false;
            }
        }
    }
    !at_start
}

fn is_reserved_joined_atom_name<S: AsRef<str>>(parts: &[S], separator: char) -> bool {
    if parts.len() == 1 {
        return is_reserved_word(parts[0].as_ref());
    }
    if !separator.is_ascii_lowercase() {
        return false;
    }
    [
        "after", "and", "andalso", "band", "begin", "bnot", "bor", "bsl", "bsr", "bxor", "case",
        "catch", "cond", "div", "else", "end", "fun", "if", "let", "maybe", "not", "of", "or",
        "orelse", "receive", "rem", "try", "when", "xor",
    ]
    .iter()
    .any(|keyword| joined_atom_name_eq(parts, separator, keyword))
}

fn joined_atom_name_eq<S: AsRef<str>>(parts: &[S], separator: char, expected: &str) -> bool {
    let mut expected = expected.chars();
    for (index, part) in parts.iter().enumerate() {
        if index != 0 && expected.next() != Some(separator) {
            return false;
        }
        for c in part.as_ref().chars() {
            if expected.next() != Some(c) {
                return false;
            }
        }
    }
    expected.next().is_none()
}

fn write_escaped_atom_char<W: core::fmt::Write>(out: &mut W, c: char) -> core::fmt::Result {
    match c {
        '\'' => out.write_str("\\'"),
        '\\' => out.write_str("\\\\"),
        '\n' => out.write_str("\\n"),
        '\r' => out.write_str("\\r"),
        '\t' => out.write_str("\\t"),
        '\u{000b}' => out.write_str("\\v"),
        '\u{0008}' => out.write_str("\\b"),
        '\u{000c}' => out.write_str("\\f"),
        '\u{001b}' => out.write_str("\\e"),
        '\u{007f}' => out.write_str("\\d"),
        c if (c as u32) < 0x20 || ((c as u32) >= 0x7F && (c as u32) < 0xA0) => {
            write!(out, "\\{:03o}", c as u32)
        }
        c => out.write_char(c),
    }
}

/// Parse one atom name from the front of `input`, returning `(atom_name,
/// remainder)` on success.
///
/// Handles both bare and single-quoted forms. The escape sequences
/// recognised inside quotes are:
/// - `\\`, `\'`, `\n`, `\r`, `\t`, `\v`, `\b`, `\f`, `\e`, `\s`, `\d`
/// - `\NNN` -- 3-digit octal (OTP-standard, as emitted by [`push_atom_name`])
/// - `\xHH` and `\x{HH...}` -- hexadecimal escapes
/// - `\^X` -- control-character escape
///
/// Returns `None` if `input` is empty or does not start with a valid atom.
///
/// The name is borrowed from `input` for the bare form and owned for the
/// quoted form, where escape sequences have to be decoded into a fresh
/// buffer. Callers that need an owned name call `.into_owned()`.
pub fn parse_atom_name(input: &str) -> Option<(Cow<'_, str>, &str)> {
    parse_atom_name_in(input, Strictness::ErlangSource)
}

/// As [`parse_atom_name`], for the display forms of [`Mfa`](crate::Mfa) and
/// [`Ref`](crate::Ref): accepts every name [`write_atom_name`] can emit,
/// including those containing U+FFFE and U+FFFF, which are valid [`Atom`]s
/// that Erlang source cannot spell.
pub(crate) fn parse_display_atom_name(input: &str) -> Option<(Cow<'_, str>, &str)> {
    parse_atom_name_in(input, Strictness::AtomDomain)
}

/// What a quoted atom may contain.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Strictness {
    /// What `erl_scan` accepts: no U+FFFE or U+FFFF.
    ErlangSource,
    /// Any [`Atom`](crate::Atom) name.
    AtomDomain,
}

fn parse_atom_name_in(input: &str, strictness: Strictness) -> Option<(Cow<'_, str>, &str)> {
    if input.starts_with('\'') {
        parse_quoted_atom_name(input, strictness).map(|(name, rest)| (Cow::Owned(name), rest))
    } else {
        parse_bare_atom_name(input).map(|(name, rest)| (Cow::Borrowed(name), rest))
    }
}

fn parse_bare_atom_name(input: &str) -> Option<(&str, &str)> {
    let mut chars = input.char_indices();
    let (_, first) = chars.next()?;
    // Bare atoms start with a lowercase ASCII letter or a Latin-1 lowercase
    // supplement character in the ß..=ÿ range (minus ÷) per erl_scan rules.
    if !is_atom_start_char(first) {
        return None;
    }
    let mut end = first.len_utf8();
    for (i, c) in chars {
        if is_atom_continuation_char(c) {
            end = i + c.len_utf8();
        } else {
            break;
        }
    }
    Some(input.split_at(end))
}

fn parse_quoted_atom_name(input: &str, strictness: Strictness) -> Option<(String, &str)> {
    // input starts with '\''
    let mut chars = input[1..].char_indices().peekable();
    // Escapes only ever shrink: no decoded name is longer than its source
    // form, so one allocation at the input's length never reallocates.
    let mut result = String::with_capacity(input.len());
    loop {
        let (i, c) = chars.next()?;
        match c {
            '\'' => {
                // closing quote; remainder is everything after the quote
                let consumed = 1 + i + 1; // opening '\'' + offset + closing '\''
                // `erl_scan`'s Unicode predicate excludes the two BMP
                // noncharacters U+FFFE and U+FFFF for literal characters,
                // backslash-escaped characters and `\x{...}` alike
                // (`erl_scan.erl` `?UNICODE`). Surrogates and values above
                // U+10FFFF are already unrepresentable as `char`.
                if strictness == Strictness::ErlangSource
                    && result.contains(['\u{fffe}', '\u{ffff}'])
                {
                    return None;
                }
                return Some((result, &input[consumed..]));
            }
            '\\' => {
                let (_, esc) = chars.next()?;
                match esc {
                    '\'' => result.push('\''),
                    '\\' => result.push('\\'),
                    'n' => result.push('\n'),
                    'r' => result.push('\r'),
                    't' => result.push('\t'),
                    'v' => result.push('\u{000b}'),
                    'b' => result.push('\u{0008}'),
                    'f' => result.push('\u{000c}'),
                    'e' => result.push('\u{001b}'),
                    's' => result.push(' '),
                    'd' => result.push('\u{007f}'),
                    'x' => {
                        let (_, first) = chars.next()?;
                        if first == '{' {
                            // Braced hex escape: \x{HH...}. Accumulated as an
                            // integer; `checked_mul` rejects the same
                            // out-of-u32-range input a radix parse would.
                            let mut codepoint: u32 = 0;
                            let mut digits = 0;
                            loop {
                                let (_, hc) = chars.next()?;
                                if hc == '}' {
                                    break;
                                }
                                let digit = hc.to_digit(16)?;
                                codepoint = codepoint.checked_mul(16)?.checked_add(digit)?;
                                digits += 1;
                            }
                            if digits == 0 {
                                return None;
                            }
                            result.push(char::from_u32(codepoint)?);
                        } else {
                            // Unbraced hex escape: exactly two hex digits.
                            if !first.is_ascii_hexdigit() {
                                return None;
                            }
                            let (_, second) = chars.next()?;
                            if !second.is_ascii_hexdigit() {
                                return None;
                            }
                            let codepoint =
                                first.to_digit(16)?.checked_mul(16)? + second.to_digit(16)?;
                            result.push(char::from_u32(codepoint)?);
                        }
                    }
                    '^' => {
                        let (_, control) = chars.next()?;
                        let codepoint = match control {
                            '?' => 0x7f,
                            '@'..='_' | 'a'..='z' => (control as u32) & 0x1f,
                            _ => return None,
                        };
                        result.push(char::from_u32(codepoint)?);
                    }
                    '0'..='7' => {
                        // Octal escape: \NNN (OTP-standard, up to 3 octal digits).
                        // First digit is already in `esc`; consume up to 2
                        // more. Three octal digits top out at 0o777, so the
                        // running value cannot overflow.
                        let mut codepoint = esc.to_digit(8)?;
                        for _ in 0..2 {
                            match chars.peek() {
                                Some(&(_, d)) if ('0'..='7').contains(&d) => {
                                    chars.next();
                                    codepoint = codepoint * 8 + d.to_digit(8)?;
                                }
                                _ => break,
                            }
                        }
                        result.push(char::from_u32(codepoint)?);
                    }
                    other => result.push(other),
                }
            }
            other => result.push(other),
        }
    }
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
        // Greek alpha, Cyrillic letters, etc. -- outside the ß-ÿ range,
        // must be quoted in Erlang source per erl_scan rules.
        assert!(!is_bare_atom_name("\u{03b1}foo")); // U+03B1 Greek alpha
        assert!(!is_bare_atom_name("\u{0436}foo")); // U+0436 Cyrillic zhe
    }

    #[test]
    fn latin1_lowercase_range_chars_are_bare_per_otp() {
        // OTP's erl_scan accepts U+00DF (ß) through U+00FF (ÿ), excluding
        // U+00F7 (÷), as valid bare-atom START characters (erl_scan.erl:638)
        // and as bare-atom CONTINUATION characters (erl_scan.erl:836).
        assert!(is_bare_atom_name("\u{00df}foo")); // ß as start
        assert!(is_bare_atom_name("\u{00e9}foo")); // é as start
        assert!(is_bare_atom_name("foo\u{00e9}")); // é as continuation
        // U+00F7 (÷) is excluded by OTP from both positions: must be quoted.
        assert!(!is_bare_atom_name("\u{00f7}foo")); // ÷ start -- excluded
        assert!(!is_bare_atom_name("foo\u{00f7}")); // ÷ continuation -- excluded
    }

    #[test]
    fn latin1_uppercase_range_chars_are_bare_continuation_per_otp() {
        // OTP's erl_scan:scan_name (erl_scan.erl:838) accepts U+00C0 (À)
        // through U+00DE (Þ), excluding U+00D7 (×), as bare-atom CONTINUATION
        // characters. This range is NOT valid at start position for atoms
        // (erl_scan.erl:640 routes it to scan_variable, not scan_atom).
        //
        // Examples: fooÉ (U+00C9), fooÀ (U+00C0), fooÞ (U+00DE) are all
        // valid bare atoms; foo× (U+00D7) must be quoted.
        assert!(is_bare_atom_name("foo\u{00c9}")); // É in continuation -- bare
        assert!(is_bare_atom_name("foo\u{00c0}")); // À in continuation -- bare
        assert!(is_bare_atom_name("foo\u{00de}")); // Þ in continuation -- bare
        // U+00D7 (×) is excluded by OTP: must be quoted.
        assert!(!is_bare_atom_name("foo\u{00d7}")); // × continuation -- excluded
        // U+00C0..=U+00DE minus U+00D7 may NOT start a bare atom (they start
        // variables in OTP); check the boundary: Þ as first char is NOT bare.
        assert!(!is_bare_atom_name("\u{00de}foo")); // Þ at start -- variable, not atom
        assert!(!is_bare_atom_name("\u{00c0}foo")); // À at start -- variable, not atom
        assert!(!is_bare_atom_name("\u{00c9}foo")); // É at start -- variable, not atom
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
            "case", "catch", "cond", "div", "else", "end", "fun", "if", "let", "maybe", "not",
            "of", "or", "orelse", "receive", "rem", "try", "when", "xor",
        ] {
            assert!(!is_bare_atom_name(kw), "expected `{kw}` to require quoting");
            assert!(
                is_reserved_word(kw),
                "expected `{kw}` to be a reserved word"
            );
        }
    }

    #[test]
    fn reserved_keywords_all_pass_the_bare_alphabet() {
        // `is_bare_atom_name` runs the keyword check *after* the alphabet
        // check, which is only equivalent to the other order because every
        // reserved word is structurally bare. Pin that: if a future OTP
        // release adds a keyword outside the lowercase-ASCII alphabet, this
        // fails rather than silently letting the keyword through unquoted.
        for kw in [
            "after", "and", "andalso", "band", "begin", "bnot", "bor", "bsl", "bsr", "bxor",
            "case", "catch", "cond", "div", "else", "end", "fun", "if", "let", "maybe", "not",
            "of", "or", "orelse", "receive", "rem", "try", "when", "xor",
        ] {
            let mut chars = kw.chars();
            let first = chars.next().expect("keyword is non-empty");
            assert!(
                is_atom_start_char(first),
                "`{kw}` must start with a bare-atom start character"
            );
            assert!(
                chars.all(is_atom_continuation_char),
                "`{kw}` must continue with bare-atom continuation characters"
            );
        }
    }

    #[test]
    fn parse_bare_atom_name_borrows_and_quoted_owns() {
        // The bare form is a slice of `input`; the quoted form has to decode
        // escapes into a fresh buffer.
        let (bare, _) = parse_atom_name("foo:bar/1").expect("parses");
        assert!(matches!(bare, Cow::Borrowed(_)), "bare name must borrow");
        let (quoted, _) = parse_atom_name("'a b'").expect("parses");
        assert!(matches!(quoted, Cow::Owned(_)), "quoted name must own");
    }

    #[test]
    fn display_parser_accepts_what_the_source_scanner_rejects() {
        // The identity display forms must read back everything
        // `write_atom_name` emits, including the two noncharacters.
        for name in ["a\u{fffe}b", "\u{ffff}"] {
            let mut written = String::new();
            write_atom_name(&mut written, name).expect("writes");
            assert!(parse_atom_name(&written).is_none(), "{written:?}");
            let (parsed, rest) = parse_display_atom_name(&written).expect("display parses");
            assert_eq!((parsed.as_ref(), rest), (name, ""));
        }
        for escaped in ["'\\x{fffe}'", "'\\x{FFFF}'"] {
            assert!(parse_display_atom_name(escaped).is_some(), "{escaped}");
        }
    }

    #[test]
    fn parser_rejects_out_of_range_hex_escape() {
        // Accumulating the codepoint as an integer must reject the same
        // out-of-u32-range input that a radix parse rejected.
        assert!(parse_atom_name("'\\x{FFFFFFFFF}'").is_none());
        // In u32 range but not a Unicode scalar value.
        assert!(parse_atom_name("'\\x{D800}'").is_none());
        // U+FFFE / U+FFFF are outside erl_scan's Unicode grammar whichever
        // way they are spelled; the neighbours stay valid.
        for rejected in [
            "'\\x{fffe}'",
            "'\\x{FFFF}'",
            "'\u{fffe}'",
            "'\u{ffff}'",
            "'\\\u{fffe}'",
            "'a\\x{fffe}b'",
        ] {
            assert!(parse_atom_name(rejected).is_none(), "{rejected}");
        }
        for accepted in ["'\\x{fffd}'", "'\u{fffd}'", "'\\x{10ffff}'", "'\u{fdd0}'"] {
            assert!(parse_atom_name(accepted).is_some(), "{accepted}");
        }
        assert!(parse_atom_name("'\\x{110000}'").is_none());
        // The largest valid scalar still parses.
        let (parsed, rest) = parse_atom_name("'\\x{10FFFF}'").expect("max scalar parses");
        assert_eq!(rest, "");
        assert_eq!(parsed, "\u{10ffff}");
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
        // OTP's io_lib:write_atom emits 3-digit octal for control chars.
        let mut s = String::new();
        push_atom_name(&mut s, "a\x01b");
        assert_eq!(s, "'a\\001b'");
    }

    #[test]
    fn push_atom_name_uses_otp_named_control_escapes() {
        let mut s = String::new();
        push_atom_name(&mut s, "a\u{000b}b\u{0008}c\u{000c}d\u{001b}e\u{007f}f");
        assert_eq!(s, "'a\\vb\\bc\\fd\\ee\\df'");
    }

    #[test]
    fn push_atom_name_escapes_c1_controls() {
        // C1 controls (0x80-0x9F) are non-printable in OTP's io_lib:write_atom
        // and must be escaped as 3-digit octal.
        let mut s = String::new();
        push_atom_name(&mut s, "a\u{80}b\u{9f}c");
        assert_eq!(s, "'a\\200b\\237c'");
    }

    #[test]
    fn del_roundtrips_through_push_and_parse() {
        // Exercises the named emitter and parser together: DEL (0x7F)
        // must survive a push_atom_name -> parse_atom_name round-trip.
        let name = "a\x7fb";
        let mut s = String::new();
        push_atom_name(&mut s, name);
        assert_eq!(s, "'a\\db'");
        let (parsed, rest) = parse_atom_name(&s).expect("parses");
        assert_eq!(rest, "");
        assert_eq!(parsed, name);
    }

    #[test]
    fn parser_accepts_braced_hex_escape_form() {
        let (parsed, rest) = parse_atom_name("'a\\x{1}b'").expect("parses hex escape");
        assert_eq!(rest, "");
        assert_eq!(parsed, "a\x01b");
    }

    #[test]
    fn parser_accepts_two_digit_hex_escape_form() {
        let (parsed, rest) = parse_atom_name("'a\\x1fb'").expect("parses hex escape");
        assert_eq!(rest, "");
        assert_eq!(parsed, "a\x1fb");
    }

    #[test]
    fn parser_accepts_named_and_caret_control_escapes() {
        let (parsed, rest) =
            parse_atom_name("'\\b\\d\\e\\f\\v\\s\\^@\\^?\\^z'").expect("parses controls");
        assert_eq!(rest, "");
        assert_eq!(
            parsed,
            "\u{0008}\u{007f}\u{001b}\u{000c}\u{000b} \0\u{007f}\u{001a}"
        );
    }

    #[test]
    fn parser_rejects_malformed_hex_and_caret_escapes() {
        assert!(parse_atom_name("'\\x1'").is_none());
        assert!(parse_atom_name("'\\x{}'").is_none());
        assert!(parse_atom_name("'\\^!'").is_none());
    }

    #[test]
    fn parser_accepts_octal_escape_form() {
        // Octal form as emitted by push_atom_name (OTP-compatible \NNN).
        let (parsed, rest) = parse_atom_name("'a\\001b'").expect("parses octal escape");
        assert_eq!(rest, "");
        assert_eq!(parsed, "a\x01b");

        let (parsed2, rest2) = parse_atom_name("'a\\177b'").expect("parses DEL as octal");
        assert_eq!(rest2, "");
        assert_eq!(parsed2, "a\x7fb");
    }

    #[test]
    fn push_atom_name_does_not_escape_a0_or_higher() {
        // OTP's write_atom never escapes characters >= 160 (io_lib.erl:936-937).
        // U+00A0 (no-break space) and higher codepoints pass through literally.
        // (The atom needs quoting because U+00A0 is not in the bare-atom
        // continuation alphabet, but the character itself is emitted as-is.)
        let mut s = String::new();
        push_atom_name(&mut s, "a\u{a0}b\u{2603}");
        assert_eq!(s, "'a\u{a0}b\u{2603}'");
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

    #[test]
    fn joined_atom_name_applies_quoting_to_complete_name() {
        let mut bare = String::new();
        write_joined_atom_name(&mut bare, &["mod", "sub"], '@').unwrap();
        assert_eq!(bare, "mod@sub");

        let mut dotted = String::new();
        write_joined_atom_name(&mut dotted, &["Elixir", "Foo"], '.').unwrap();
        assert_eq!(dotted, "'Elixir.Foo'");

        let mut escaped = String::new();
        write_joined_atom_name(&mut escaped, &["odd module", "it's"], '@').unwrap();
        assert_eq!(escaped, "'odd module@it\\'s'");
    }

    #[test]
    fn joined_atom_name_handles_empty_and_reserved_names() {
        let mut empty = String::new();
        write_joined_atom_name::<_, &str>(&mut empty, &[], '@').unwrap();
        assert_eq!(empty, "''");

        let mut reserved = String::new();
        write_joined_atom_name(&mut reserved, &["case"], '@').unwrap();
        assert_eq!(reserved, "'case'");

        let mut joined_reserved = String::new();
        write_joined_atom_name(&mut joined_reserved, &["ca", "e"], 's').unwrap();
        assert_eq!(joined_reserved, "'case'");

        let mut empty_first_part = String::new();
        write_joined_atom_name(&mut empty_first_part, &["", "part"], '@').unwrap();
        assert_eq!(empty_first_part, "'@part'");
    }

    #[test]
    fn parse_bare_atom_name_roundtrips() {
        for name in &["foo", "bar_baz", "a1", "ok", "foo@bar"] {
            let mut s = String::new();
            push_atom_name(&mut s, name);
            let (parsed, rest) = parse_atom_name(&s).unwrap();
            assert_eq!(&parsed, name);
            assert_eq!(rest, "");
        }
    }

    #[test]
    fn parse_quoted_atom_name_roundtrips() {
        for name in &["hello world", "foo bar", "is-ok?", "case", "a'b\\c", ""] {
            let mut s = String::new();
            push_atom_name(&mut s, name);
            let (parsed, rest) = parse_atom_name(&s).unwrap();
            assert_eq!(&parsed, name);
            assert_eq!(rest, "");
        }
    }

    #[test]
    fn parse_atom_name_leaves_trailing_input() {
        let (parsed, rest) = parse_atom_name("foo:bar/1").unwrap();
        assert_eq!(parsed, "foo");
        assert_eq!(rest, ":bar/1");

        let (parsed, rest) = parse_atom_name("'hello world':foo/0").unwrap();
        assert_eq!(parsed, "hello world");
        assert_eq!(rest, ":foo/0");
    }
}
