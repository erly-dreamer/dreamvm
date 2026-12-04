//! Error types for `erly_release::appup`.
//!
//! All variants surface structural problems in the input term; none
//! carry source positions (`.appup` terms have none).

use thiserror::Error;

/// Error returned by [`super::from_term`] when the input term does not
/// conform to the `.appup` grammar.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AppupError {
    /// The top-level term is not a 3-tuple `{Vsn, Upgrades, Downgrades}`.
    #[error("malformed toplevel: {detail}")]
    MalformedToplevel {
        /// Specific reason the top-level structure was rejected.
        detail: ToplevelDetail,
    },

    /// A versioned entry (`UpFromVsn` or `DownToVsn`) could not be read:
    /// either the entry is not a `{Vsn, Instructions}` 2-tuple, or its
    /// version-match slot is neither a string (exact version) nor a binary
    /// (regex). This variant is specifically about the entry tuple and its
    /// version-match slot, not the instruction list.
    #[error("malformed version match ({side}): {detail}")]
    MalformedVersionMatch {
        /// Which side of the appup (upgrades or downgrades) contained the error.
        side: VersionSide,
        /// Human-readable description of the problem.
        detail: String,
    },

    /// The instructions list within a versioned entry was not a proper list.
    #[error("malformed instruction list ({side}): {detail}")]
    MalformedInstructionList {
        /// Which side of the appup (upgrades or downgrades).
        side: VersionSide,
        /// Human-readable description; includes the entry's one-based
        /// position and version selector.
        detail: String,
    },

    /// The instruction list contained a tuple whose tag atom is not
    /// recognised by this implementation. [`super::from_term`] fails the
    /// whole descriptor on the first such tag: there is no partial parse
    /// that skips unknown instructions and returns the rest.
    #[error("unknown instruction tag: {tag:?}")]
    UnknownInstructionTag {
        /// The atom at position 0 of the tuple (or the bare atom itself).
        tag: String,
    },

    /// A recognised instruction tag appeared with a tuple arity that
    /// does not match any of the documented forms.
    #[error(
        "unsupported instruction shape: tag={tag:?} expected arity in {expected_arities:?}, got {actual_arity}"
    )]
    UnsupportedInstructionShape {
        /// The instruction tag.
        tag: String,
        /// Every tuple arity this implementation supports for the
        /// instruction. Some appup instructions accept more than one tuple
        /// shape, so all supported arities are reported. A supported arity
        /// can still be rejected later by per-field validation (see
        /// [`AppupError::BadInstructionField`]).
        expected_arities: &'static [u8],
        /// The actual tuple arity received.
        actual_arity: usize,
    },

    /// A field within a recognised instruction contained a term that
    /// could not be decoded as the expected type.
    #[error("bad instruction field: {tag}.{field}: {detail}")]
    BadInstructionField {
        /// The instruction tag (e.g. `"update"`, `"load_module"`).
        tag: &'static str,
        /// The field name within the instruction (e.g. `"pre_purge"`, `"timeout"`).
        field: &'static str,
        /// Human-readable description of what was wrong.
        detail: String,
    },

    /// The input term had a different shape than expected at some
    /// structural position (e.g. expected a tuple, found an integer).
    ///
    /// This is a term-shape error, independent of how the term arrived:
    /// it fires the same way whether the input was decoded from ETF bytes
    /// or parsed from `.appup` source text.
    #[error("term shape mismatch: expected {expected}, found {found}")]
    EtfShapeMismatch {
        /// Description of the expected shape.
        expected: &'static str,
        /// Description of what was actually found.
        found: &'static str,
    },

    /// `from_source_bytes` failed in the `erly_etf::consult` layer (lex / parse
    /// of the source-text input).
    ///
    /// The typed [`erly_etf::consult::ParseError`] is preserved so callers can
    /// inspect the source position (`line`, `col`) and failure kind without
    /// string-parsing the message.
    #[error("source-text parse error: {source}")]
    SourceParse {
        /// The structured parse error, including source position and kind.
        #[source]
        source: erly_etf::consult::ParseError,
    },
}

/// Specific reason the top-level 3-tuple was rejected.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToplevelDetail {
    /// The term was not a tuple at all.
    NotATuple,
    /// The tuple had the wrong number of elements (not 3).
    BadArity {
        /// The actual number of elements.
        actual_arity: usize,
    },
    /// The first element (current version) was not a string.
    CurrentVsnNotString,
    /// The second element (upgrade list) was not a list.
    UpgradesNotList,
    /// The third element (downgrade list) was not a list.
    DowngradesNotList,
}

impl std::fmt::Display for ToplevelDetail {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ToplevelDetail::NotATuple => write!(f, "not a tuple"),
            ToplevelDetail::BadArity { actual_arity } => {
                write!(f, "expected 3-tuple, got {actual_arity}-tuple")
            }
            ToplevelDetail::CurrentVsnNotString => {
                write!(f, "current version (element 1) is not a string")
            }
            ToplevelDetail::UpgradesNotList => {
                write!(f, "upgrades (element 2) is not a proper list")
            }
            ToplevelDetail::DowngradesNotList => {
                write!(f, "downgrades (element 3) is not a proper list")
            }
        }
    }
}

/// Which direction of the appup a version-match error occurred in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionSide {
    /// The upgrades list (`[{UpFromVsn, Instructions}]`).
    Up,
    /// The downgrades list (`[{DownToVsn, Instructions}]`).
    Down,
}

impl std::fmt::Display for VersionSide {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VersionSide::Up => write!(f, "up"),
            VersionSide::Down => write!(f, "down"),
        }
    }
}
