//! Parse errors for the `ei_format` term scanner.

use thiserror::Error;

/// A failure to parse an `ei_format` term from a text slice.
///
/// `ei_format` collapses every rejection to a single `-1` and
/// `erl_call` maps that to one generic "Failed to parse arguments"
/// message. This type keeps a small set of variants that distinguish
/// the structural origin of the rejection (the information the C
/// scanner had at the point it gave up), carrying the byte offset
/// where the scan stopped for diagnostics.
///
/// The parser reproduces `ei`'s accepted surface and rejects exactly
/// what `ei` rejects. It does not promise the same internal
/// `-1`-propagation path on a rejected input; the typed variants
/// exist for Rust callers that want more detail than `erl_call`
/// surfaces.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("ei_format parse error at byte {offset}: {kind}")]
pub struct ParseError {
    /// Byte offset into the input where the scanner gave up.
    pub offset: usize,
    /// The structural origin of the rejection.
    pub kind: ParseErrorKind,
}

/// The structural origin of an `ei_format` parse rejection.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ParseErrorKind {
    /// Empty or all-whitespace input, or end of input (possibly after
    /// whitespace) while an open compound frame is still awaiting a child,
    /// e.g. an unterminated `[`, `{`, or `#{`.
    #[error("empty input")]
    Empty,
    /// A byte that the scanner does not accept in this position: a
    /// leading `<` (binaries are rejected), `~` (the vararg format
    /// path, unusable without varargs), an uppercase or punctuation
    /// atom-start, a bare `.`, and so on.
    #[error("unexpected byte")]
    UnexpectedByte,
    /// A `"..."` string with no closing quote before end of input.
    #[error("unterminated string")]
    UnterminatedString,
    /// A `'...'` quoted atom with no closing quote before end of
    /// input.
    #[error("unterminated quoted atom")]
    UnterminatedQuotedAtom,
    /// A `'...'` quoted atom whose byte length is at least 256.
    /// `ei` rejects over-long quoted atoms; bare atoms of the same
    /// length are truncated instead. This asymmetry matches OTP's `ei`
    /// scanner.
    #[error("quoted atom too long")]
    AtomTooLong,
    /// A malformed list such as `[1,]`, `[,1]`, `[1|2,3]`, or a `|`
    /// not followed by `]`.
    #[error("malformed list")]
    BadList,
    /// A malformed tuple such as `{1,}`, `{,}`, or a trailing comma.
    #[error("malformed tuple")]
    BadTuple,
    /// A malformed map such as `#{a =>}`, a missing `=>`, or a
    /// trailing comma.
    #[error("malformed map")]
    BadMap,
    /// A float literal that does not yield a finite `f64` -- in practice one
    /// whose magnitude overflows (e.g. `1.0e999`).
    ///
    /// `ei` rejects it too: `sscanf("%lf")` yields `HUGE_VAL` (infinity), and
    /// `pdigit` hands that straight to `ei_x_encode_double`, whose
    /// `ei_encode_double` returns `-1` for any non-finite value
    /// (`lib/erl_interface/src/encode/encode_double.c` -- "Erlang does not
    /// handle Inf and NaN"). The offset names the first byte of the literal.
    #[error("float literal does not yield a finite f64")]
    BadFloat,
}

impl ParseError {
    pub(crate) fn new(offset: usize, kind: ParseErrorKind) -> Self {
        Self { offset, kind }
    }
}
