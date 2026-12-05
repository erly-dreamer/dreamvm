//! Parse error types for the consult parser.
//!
//! Every public error carries a source position (`line`, `col`, both 1-indexed)
//! and a typed [`ParseErrorKind`] so callers can branch on the failure mode
//! without string-matching.

use thiserror::Error;

/// A parse failure with source position.
///
/// `line` and `col` are 1-indexed character columns from the start of the
/// input. They point to the offending token or character; for
/// `UnexpectedEndOfInput` there is no offending token, so the position is
/// the start of the last token in the input (1:1 for empty input). `col`
/// counts Unicode characters, not bytes, matching OTP's `erl_scan` column
/// semantics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    /// 1-indexed line number.
    pub line: u32,
    /// 1-indexed character column within the line.
    pub col: u32,
    /// The specific failure mode.
    pub kind: ParseErrorKind,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "parse error at {}:{}: {}",
            self.line, self.col, self.kind
        )
    }
}

impl std::error::Error for ParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        None
    }
}

/// The failure mode, with any relevant detail.
#[allow(missing_docs)] // variant fields are described by #[error] messages
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseErrorKind {
    /// The input was empty (no term found before EOF).
    #[error("empty input")]
    EmptyInput,

    /// Unexpected end of input while expecting more tokens.
    #[error("unexpected end of input, expected {expected}")]
    UnexpectedEndOfInput { expected: &'static str },

    /// A token was found where a different one was expected.
    #[error("unexpected token: expected {expected}, found {found}")]
    UnexpectedToken {
        expected: &'static str,
        found: String,
    },

    /// A double-quoted string was opened but not closed.
    #[error("unterminated string literal")]
    UnterminatedString,

    /// A single-quoted atom was opened but not closed.
    #[error("unterminated atom literal")]
    UnterminatedAtom,

    /// A binary `<<...>>` was opened but not closed.
    #[error("unterminated binary literal")]
    UnterminatedBinary,

    /// A bad character escape sequence inside a char literal (`$...`).
    #[error("bad char escape: {detail}")]
    BadCharEscape { detail: String },

    /// A bad escape sequence inside a double-quoted string.
    #[error("bad string escape: {detail}")]
    BadStringEscape { detail: String },

    /// A bad escape sequence inside a single-quoted atom.
    #[error("bad atom escape: {detail}")]
    BadAtomEscape { detail: String },

    /// An integer literal that cannot be parsed (bad base prefix, overflow, etc.).
    #[error("bad integer: {detail}")]
    BadInteger { detail: String },

    /// A float literal that cannot be parsed (non-finite, bad syntax).
    #[error("bad float: {detail}")]
    BadFloat { detail: String },

    /// A binary segment with an unsupported or invalid specifier.
    #[error("bad binary segment: {detail}")]
    BadBinarySegment { detail: String },

    /// A binary segment whose effective bit length exceeds the parser's
    /// per-segment output bound.
    ///
    /// `<<Value:Size/unit:Unit>>` names its own output size in source, so a
    /// short literal can request an arbitrarily large binary
    /// (`<<1:100000000>>` is eighteen source bytes and 12.5 MB of output).
    /// The bound is this parser's deliberate resource cap, stricter than
    /// OTP's limit: valid source can hit it, so the error reports the
    /// policy, not a fault. `bits` is what the segment asked for,
    /// `limit` is what the parser will build.
    ///
    /// `bits` is a `u128` because it is `Size * Unit` read from source and
    /// both factors are `usize`: the product of two `usize` values does not
    /// fit a `usize`, and reporting a saturated or truncated figure would
    /// misstate what the source asked for. `limit` stays `usize` because it
    /// is a fixed constant well inside the range.
    #[error("binary segment of {bits} bits exceeds the supported limit of {limit}")]
    BinarySegmentTooLarge { bits: u128, limit: usize },

    /// Syntax that is valid Erlang but outside the `file:consult/1` surface
    /// (records, variables, expressions, function calls).
    #[error("unsupported syntax: {shape}")]
    UnsupportedSyntax { shape: &'static str },

    /// `parse_term` only: content was found after the period terminator.
    #[error("trailing content after period")]
    TrailingContent,

    /// A source file using UTF-8 contains an invalid byte sequence.
    #[error("invalid UTF-8: {detail}")]
    InvalidUtf8 { detail: String },

    /// An atom name exceeds OTP's 255-character limit.
    #[error("atom too long: {detail}")]
    AtomTooLong { detail: String },

    /// Two adjacent double-quoted string literals with no intervening
    /// whitespace (e.g. `"abc""def"`).
    ///
    /// OTP `erl_scan.erl:1502-1505` (`scan_string_concat/6`) rejects this
    /// with `format_error(string_concat)` -> "adjacent string literals
    /// without intervening white space".
    #[error("adjacent string literals without intervening white space")]
    AdjacentStringLiterals,

    /// A raw character in a string, atom, or char literal that OTP's
    /// `erl_scan` rejects.
    ///
    /// Mirrors OTP's `?UNICODE(C)` macro (`erl_scan.erl:464-468`): rejects
    /// surrogates (`0xD800..=0xDFFF`), non-characters (`0xFFFE`, `0xFFFF`),
    /// and values above `0x10FFFF`. Rust's `char` already excludes
    /// surrogates and >0x10FFFF, so in practice only `0xFFFE` and `0xFFFF`
    /// reach this variant, and those are representable scalar values the
    /// lexer refuses, not invalid ones.
    #[error("illegal character: codepoint U+{codepoint:04X} is not valid in Erlang source text")]
    IllegalCharacter { codepoint: u32 },
}
