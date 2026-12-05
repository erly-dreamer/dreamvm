//! Parser errors.

use std::fmt;

use erly_symbols::{Atom, AtomError};

use crate::erl_ast::anno::AnnoError;

/// Errors returned by [`crate::erl_ast::parse_forms`] and [`crate::erl_ast::parse_form`].
///
/// Every place a malformed form term reaches the parser surfaces
/// here as a typed variant. No `panic!` on user input.
#[derive(Debug)]
pub enum ParseError {
    /// Expected a tuple at this position; got something else.
    ExpectedTuple {
        /// Description of what was actually seen.
        got: TermDescription,
    },
    /// Expected an atom at this position; got something else.
    ExpectedAtom {
        /// Description of what was actually seen.
        got: TermDescription,
    },
    /// Expected an integer at this position; got something else.
    ExpectedInteger {
        /// Description of what was actually seen.
        got: TermDescription,
    },
    /// Expected a float at this position; got something else.
    ExpectedFloat {
        /// Description of what was actually seen.
        got: TermDescription,
    },
    /// Expected a list (proper or `Nil`) at this position; got
    /// something else.
    ExpectedList {
        /// Description of what was actually seen.
        got: TermDescription,
    },
    /// Expected a non-empty list at this position; got `[]`.
    ExpectedNonEmptyList {
        /// Form / expression / type tag whose slot was empty.
        form: &'static str,
    },
    /// Expected a string-shaped term (a binary, a proper list of
    /// integer codepoints, or the empty list); got something else, or a
    /// binary that is not valid UTF-8.
    ExpectedString {
        /// Description of what was actually seen.
        got: TermDescription,
    },
    /// A tuple of the wrong size for the form it claims to be.
    WrongArity {
        /// Expected tuple arity.
        expected: usize,
        /// A second accepted arity, when the form admits two shapes
        /// (e.g. a spec name may be a local 2-tuple or a remote 3-tuple).
        expected_alt: Option<usize>,
        /// Actual tuple arity.
        got: usize,
        /// Form / expression / type tag the tuple claimed.
        form: &'static str,
    },
    /// A tagged tuple whose tag is not in the absform vocabulary at
    /// this position (top-level form).
    UnknownFormTag {
        /// The unrecognised tag.
        tag: Atom,
    },
    /// A name position that accepts a bare atom or the wildcard
    /// variable `_` (record field names, record field initialiser
    /// targets) saw a variable with a concrete name instead.
    ExpectedWildcard {
        /// The variable name that appeared.
        got: Atom,
    },
    /// A record-name position (`#Name{}`, `#Module:Name{}`, or `[]`
    /// for the wildcard) saw a term of another shape.
    ExpectedRecordName {
        /// Description of what was actually seen.
        got: TermDescription,
    },
    /// A tagged tuple whose tag is not in the absform vocabulary at
    /// an expression / pattern position.
    UnknownExpressionTag {
        /// The unrecognised tag.
        tag: Atom,
    },
    /// A tagged tuple whose tag is not in the absform vocabulary at
    /// a type-expression position.
    UnknownTypeTag {
        /// The unrecognised tag.
        tag: Atom,
    },
    /// The ANNO term failed to decode.
    BadAnnotation {
        /// Underlying error from the annotation decoder.
        source: AnnoError,
    },
    /// An embedded atom term exceeded OTP's 255-character cap during
    /// reconstruction via `Atom::from_str`.
    ///
    /// `Term::Atom` values are already validated at construction, so the
    /// strings reaching these reconstructions come from carried atoms and
    /// cannot exceed the cap; the variant completes the reconstruction
    /// error domain (`FromStr` cannot fail any other way).
    BadAtomInForm {
        /// Underlying construction error.
        source: AtomError,
    },
    /// A value claiming to fit a narrower width didn't (arity
    /// overflow, line number out of range, etc.).
    BadIntegerWidth {
        /// Where the conversion was attempted.
        context: &'static str,
    },
    /// A constant integer expression in a type has no integer value:
    /// it divides by zero or exceeds the BEAM's largest integer. OTP's
    /// linter rejects both.
    IntegerOverflow {
        /// Where the overflow was detected.
        context: &'static str,
    },
    /// An integer value in a string-position codepoint list is not a
    /// valid Unicode scalar (e.g., a surrogate or a value above
    /// `0x10FFFF`). The absform carries string positions as lists of
    /// integers, and a term that arrived outside a source literal (for
    /// example, decoded from ETF) may carry any integer in that list;
    /// converting it to a Rust `String` requires valid Unicode scalars.
    /// (Source literals cannot produce these values: OTP's scanner
    /// validates `\x{...}` escape values against the scalar range.)
    InvalidCodepoint {
        /// The offending codepoint value.
        value: u32,
    },
    /// Expressions or types nest deeper than
    /// [`MAX_NESTING_DEPTH`](crate::MAX_NESTING_DEPTH).
    NestingTooDeep {
        /// The nesting limit that was exceeded.
        limit: usize,
    },
    /// A list expression or pattern has more than
    /// [`MAX_LIST_LENGTH`](crate::MAX_LIST_LENGTH) elements.
    ListTooLong {
        /// The element limit that was exceeded.
        limit: usize,
    },
    /// `-module/1` not present in the form list. Treated as fatal:
    /// every Erlang module is required to carry exactly one
    /// `-module/1` attribute.
    ModuleAttributeMissing,
    /// Two `-module` attributes. OTP's compiler rejects this; so do
    /// we.
    DuplicateModuleAttribute,
    /// An `{error, _}` or `{warning, _}` form in the input. `Dbgi`
    /// never carries these; surface rather than drop.
    ParseMarkerInDbgi {
        /// Which marker was seen.
        kind: ParseMarker,
    },
}

/// Which absform parse marker (error or warning) was encountered.
///
/// The reader observes `{error, _}` and `{warning, _}` marker forms in
/// abstract form lists (OTP's preprocessor emits them into the form
/// stream `epp:parse_file/1` returns) and reports either marker as a
/// typed error instead of decoding it as a form, whatever produced the
/// list it appeared in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseMarker {
    /// `{error, ErrorInfo}` form.
    Error,
    /// `{warning, WarningInfo}` form.
    Warning,
}

/// A small printable summary of a [`erly_etf::Term`]'s top-level
/// shape, suitable for embedding in error messages without dumping
/// the full decoded term.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TermDescription {
    /// Atom with the given name.
    Atom(String),
    /// Integer (any width).
    Integer,
    /// Float.
    Float,
    /// Tuple with the given arity.
    Tuple {
        /// Tuple arity.
        arity: usize,
    },
    /// Proper or improper list with the given length.
    List {
        /// List length (head count, ignoring the tail's shape).
        length: usize,
    },
    /// Empty list (`[]`).
    Nil,
    /// Map with the given entry count.
    Map {
        /// Number of key/value pairs.
        entries: usize,
    },
    /// Native record with the given field count.
    NativeRecord {
        /// Number of fields.
        fields: usize,
    },
    /// Binary with the given byte length.
    Binary {
        /// Byte length.
        bytes: usize,
    },
    /// Bit-binary, described by its buffer length and the significant bits
    /// in its trailing byte. Renders as the bit total: a nine-bit value is
    /// `bitbinary(9b)`, where `bitbinary(2+1b)` reads naturally as two
    /// bytes *plus* one bit and overstates it.
    BitBinary {
        /// Whole bytes in the binary.
        bytes: usize,
        /// Significant bits in the trailing byte (1..=8).
        bits_in_last_byte: u8,
    },
    /// Pid.
    Pid,
    /// Port.
    Port,
    /// Reference.
    Reference,
    /// `EXPORT_EXT` (a `fun M:F/A` reference).
    Export,
    /// `NEW_FUN_EXT` (a compiled-fun reference).
    NewFun,
}

/// Total significant bits in a bitstring whose buffer is `bytes` long and
/// whose final byte carries `bits_in_last_byte` significant bits.
///
/// The empty bitstring (`bytes == 0`, `bits_in_last_byte == 0`) is zero bits.
/// Mirrors the same helper behind `erly_etf::TermDescription`'s rendering.
fn bit_total(bytes: usize, bits_in_last_byte: u8) -> usize {
    bytes.saturating_sub(1) * 8 + bits_in_last_byte as usize
}

impl fmt::Display for TermDescription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TermDescription::Atom(name) => write!(f, "atom({name})"),
            TermDescription::Integer => f.write_str("integer"),
            TermDescription::Float => f.write_str("float"),
            TermDescription::Tuple { arity } => write!(f, "tuple({arity})"),
            TermDescription::List { length } => write!(f, "list({length})"),
            TermDescription::Nil => f.write_str("nil"),
            TermDescription::Map { entries } => write!(f, "map({entries})"),
            TermDescription::NativeRecord { fields } => write!(f, "native_record({fields})"),
            TermDescription::Binary { bytes } => write!(f, "binary({bytes})"),
            TermDescription::BitBinary {
                bytes,
                bits_in_last_byte,
            } => write!(f, "bitbinary({}b)", bit_total(*bytes, *bits_in_last_byte)),
            TermDescription::Pid => f.write_str("pid"),
            TermDescription::Port => f.write_str("port"),
            TermDescription::Reference => f.write_str("reference"),
            TermDescription::Export => f.write_str("export"),
            TermDescription::NewFun => f.write_str("new_fun"),
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::ExpectedTuple { got } => write!(f, "expected tuple, got {got}"),
            ParseError::ExpectedAtom { got } => write!(f, "expected atom, got {got}"),
            ParseError::ExpectedInteger { got } => write!(f, "expected integer, got {got}"),
            ParseError::ExpectedFloat { got } => write!(f, "expected float, got {got}"),
            ParseError::ExpectedList { got } => write!(f, "expected list, got {got}"),
            ParseError::ExpectedNonEmptyList { form } => {
                write!(f, "{form}: expected non-empty list")
            }
            ParseError::ExpectedString { got } => {
                write!(f, "expected string-shaped term, got {got}")
            }
            ParseError::WrongArity {
                expected,
                expected_alt,
                got,
                form,
            } => match expected_alt {
                Some(alt) => write!(f, "{form}: expected arity {expected} or {alt}, got {got}"),
                None => write!(f, "{form}: expected arity {expected}, got {got}"),
            },
            ParseError::UnknownFormTag { tag } => write!(f, "unknown form tag `{tag}`"),
            ParseError::ExpectedWildcard { got } => {
                write!(
                    f,
                    "expected the wildcard variable `_` in this name position, got variable `{got}`"
                )
            }
            ParseError::ExpectedRecordName { got } => {
                write!(
                    f,
                    "expected a record name (an atom, {{Module, Name}}, or []), got {got}"
                )
            }
            ParseError::UnknownExpressionTag { tag } => {
                write!(f, "unknown expression tag `{tag}`")
            }
            ParseError::UnknownTypeTag { tag } => write!(f, "unknown type tag `{tag}`"),
            ParseError::BadAnnotation { source } => write!(f, "bad ANNO: {source}"),
            ParseError::BadAtomInForm { source } => write!(f, "bad atom in form: {source}"),
            ParseError::BadIntegerWidth { context } => {
                write!(f, "integer width overflow ({context})")
            }
            ParseError::IntegerOverflow { context } => {
                write!(f, "integer overflow ({context})")
            }
            ParseError::InvalidCodepoint { value } => {
                write!(f, "invalid Unicode codepoint 0x{value:x} in string")
            }
            ParseError::NestingTooDeep { limit } => {
                write!(
                    f,
                    "expressions or types nest deeper than the reader limit of {limit}"
                )
            }
            ParseError::ListTooLong { limit } => {
                write!(f, "list has more than the reader limit of {limit} elements")
            }
            ParseError::ModuleAttributeMissing => f.write_str("-module attribute missing"),
            ParseError::DuplicateModuleAttribute => f.write_str("duplicate -module attribute"),
            ParseError::ParseMarkerInDbgi { kind } => match kind {
                ParseMarker::Error => f.write_str("parse {error, _} marker in abstract form list"),
                ParseMarker::Warning => {
                    f.write_str("parse {warning, _} marker in abstract form list")
                }
            },
        }
    }
}

impl std::error::Error for ParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ParseError::BadAnnotation { source } => Some(source),
            ParseError::BadAtomInForm { source } => Some(source),
            _ => None,
        }
    }
}
