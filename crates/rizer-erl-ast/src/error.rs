//! Parser errors.

use std::fmt;
use std::num::TryFromIntError;

use rizer_symbols::{Atom, AtomError};

use crate::anno::AnnoError;

/// Errors returned by [`crate::parse_forms`] and [`crate::parse_form`].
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
    /// Expected a list (proper or `Nil`) at this position; got
    /// something else.
    ExpectedList {
        /// Description of what was actually seen.
        got: TermDescription,
    },
    /// Expected a string-shaped term (`Term::String` or a list of
    /// integer codepoints); got something else.
    ExpectedString {
        /// Description of what was actually seen.
        got: TermDescription,
    },
    /// A tuple of the wrong size for the form it claims to be.
    WrongArity {
        /// Expected tuple arity.
        expected: usize,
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
    /// An embedded atom term failed `Atom::from_utf8` validation.
    BadAtomInForm {
        /// Underlying construction error.
        source: AtomError,
    },
    /// A value claiming to fit a narrower width didn't (arity
    /// overflow, line number out of range, etc.).
    BadIntegerWidth {
        /// Underlying conversion error.
        source: TryFromIntError,
        /// Where the conversion was attempted.
        context: &'static str,
    },
    /// `-module/1` not present in the form list. v0.1 treats this
    /// as fatal.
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
    /// A form, expression, or type-expression shape that this version
    /// of the parser does not yet decode. Distinct from
    /// `UnknownFormTag` -- the tag is recognised but the body has not
    /// been wired up. Drops out of the surface as later slices land.
    Unimplemented {
        /// Form / expression / type tag whose decoder is not yet
        /// implemented (e.g. `function`, `record`, `type`, `spec`).
        form: &'static str,
    },
}

/// Which absform parse marker (error or warning) was encountered.
///
/// Both shapes appear in `erl_parse:parse_file/1` output but never
/// in a `Dbgi`-stored form list; surfacing them as a typed error
/// signals to the caller that they are feeding us a freshly-parsed
/// form list rather than a `Dbgi` payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ParseMarker {
    /// `{error, ErrorInfo}` form.
    Error,
    /// `{warning, WarningInfo}` form.
    Warning,
}

/// A small printable summary of a [`rizer_etf::Term`]'s top-level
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
    /// Binary with the given byte length.
    Binary {
        /// Byte length.
        bytes: usize,
    },
    /// Bit-binary with bytes plus trailing bits.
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
    /// String (legacy `STRING_EXT`).
    String {
        /// Byte length.
        bytes: usize,
    },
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
            TermDescription::Binary { bytes } => write!(f, "binary({bytes})"),
            TermDescription::BitBinary {
                bytes,
                bits_in_last_byte,
            } => write!(f, "bitbinary({bytes}+{bits_in_last_byte}b)"),
            TermDescription::Pid => f.write_str("pid"),
            TermDescription::Port => f.write_str("port"),
            TermDescription::Reference => f.write_str("reference"),
            TermDescription::Export => f.write_str("export"),
            TermDescription::NewFun => f.write_str("new_fun"),
            TermDescription::String { bytes } => write!(f, "string({bytes})"),
        }
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ParseError::ExpectedTuple { got } => write!(f, "expected tuple, got {got}"),
            ParseError::ExpectedAtom { got } => write!(f, "expected atom, got {got}"),
            ParseError::ExpectedInteger { got } => write!(f, "expected integer, got {got}"),
            ParseError::ExpectedList { got } => write!(f, "expected list, got {got}"),
            ParseError::ExpectedString { got } => {
                write!(f, "expected string-shaped term, got {got}")
            }
            ParseError::WrongArity {
                expected,
                got,
                form,
            } => write!(f, "{form}: expected arity {expected}, got {got}"),
            ParseError::UnknownFormTag { tag } => write!(f, "unknown form tag `{tag}`"),
            ParseError::UnknownExpressionTag { tag } => {
                write!(f, "unknown expression tag `{tag}`")
            }
            ParseError::UnknownTypeTag { tag } => write!(f, "unknown type tag `{tag}`"),
            ParseError::BadAnnotation { source } => write!(f, "bad ANNO: {source}"),
            ParseError::BadAtomInForm { source } => write!(f, "bad atom in form: {source}"),
            ParseError::BadIntegerWidth { source, context } => {
                write!(f, "integer width ({context}): {source}")
            }
            ParseError::ModuleAttributeMissing => f.write_str("-module attribute missing"),
            ParseError::DuplicateModuleAttribute => f.write_str("duplicate -module attribute"),
            ParseError::ParseMarkerInDbgi { kind } => match kind {
                ParseMarker::Error => f.write_str("parse {error, _} marker in Dbgi form list"),
                ParseMarker::Warning => f.write_str("parse {warning, _} marker in Dbgi form list"),
            },
            ParseError::Unimplemented { form } => {
                write!(f, "decoder for `{form}` is not yet implemented")
            }
        }
    }
}

impl std::error::Error for ParseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            ParseError::BadAnnotation { source } => Some(source),
            ParseError::BadAtomInForm { source } => Some(source),
            ParseError::BadIntegerWidth { source, .. } => Some(source),
            _ => None,
        }
    }
}
