//! Parse errors for the `ei_format` term scanner.

use thiserror::Error;

/// A failure to parse an `ei_format` term from a text slice.
///
/// `ei_format` collapses every rejection to a single `-1` and
/// `erl_call` maps that to one generic "Failed to parse arguments"
/// message. This type keeps a small, honest set of variants that
/// distinguish the structural origin of the rejection (the
/// information the C scanner actually had at the point it gave up),
/// carrying the byte offset where the scan stopped for diagnostics.
///
/// See `docs/crates/erly-ei-term.md` ("Faithful structural port, not
/// bug-for-bug malformed-input minutiae"): the parser reproduces
/// `ei`'s *accepted* surface byte-for-byte, and rejects exactly what
/// `ei` rejects -- but it does not promise the same internal
/// `-1`-propagation path on a rejected input.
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
    /// Empty or all-whitespace input. `eiformat` skips leading
    /// whitespace and then finds the terminating NUL, failing the
    /// default arm.
    #[error("empty input")]
    Empty,
    /// A byte that no `eiformat` arm accepts in this position: a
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
    /// A `'...'` quoted atom whose byte length is `>= MAXATOMLEN`
    /// (256). `ei` rejects over-long quoted atoms (unlike bare atoms,
    /// which truncate at 255): `pquotedatom` calls
    /// `ei_x_encode_atom_len` without the pre-clamp `patom` applies, so
    /// `ei_encode_atom_len_as`'s `len >= MAXATOMLEN` guard fires.
    #[error("quoted atom too long")]
    AtomTooLong,
    /// `plist` returned `-1`: a malformed list such as `[1,]`,
    /// `[,1]`-after-comma, `[1|2,3]`, or a `|` not followed by `]`.
    #[error("malformed list")]
    BadList,
    /// `ptuple` returned `-1`: a malformed tuple such as `{1,}`,
    /// `{,}`, or a trailing comma.
    #[error("malformed tuple")]
    BadTuple,
    /// `pmap` returned `-1`: a malformed map such as `#{a =>}`,
    /// a missing `=>`, or a trailing comma.
    #[error("malformed map")]
    BadMap,
}

impl ParseError {
    pub(crate) fn new(offset: usize, kind: ParseErrorKind) -> Self {
        Self { offset, kind }
    }
}
