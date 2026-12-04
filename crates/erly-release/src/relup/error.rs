//! Error types for `erly-release`'s `relup` codec.
//!
//! The term-shape variants surface structural problems in the decoded
//! `.relup` term and carry no source positions (the term itself has
//! none). The one exception is [`RelupError::SourceParse`]: it reports a
//! failure of the `erly_etf::consult` source-text parser (only reachable
//! through `from_source_bytes`) and preserves that parser's `line` / `col`
//! position.

use thiserror::Error;

/// Error returned by [`super::from_term`] and [`super::from_source_bytes`]
/// when the input term does not conform to the `.relup` grammar.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RelupError {
    /// The top-level term is not a 3-tuple `{Vsn, Upgrades, Downgrades}`.
    #[error("malformed toplevel: {detail}")]
    MalformedToplevel {
        /// Specific reason the top-level structure was rejected.
        detail: ToplevelDetail,
    },

    /// A version entry (`UpFromVsn` or `DownToVsn`) could not be parsed
    /// as a string. Binary is not valid here -- relup files use only exact
    /// string versions (regex resolution happens in `systools:make_relup`).
    #[error("malformed version ({side}): {detail}")]
    MalformedVersion {
        /// Which side of the relup (upgrades or downgrades) contained the error.
        side: VersionSide,
        /// Human-readable description of the problem.
        detail: String,
    },

    /// A script list entry is not a 3-tuple `{Vsn, Descr, Instructions}`.
    ///
    /// Relup entries are **3-tuples** (unlike appup's 2-tuples). A 2-tuple
    /// or any other shape at this position is rejected.
    #[error("malformed script entry ({side}): {detail}")]
    MalformedScriptEntry {
        /// Which side of the relup (upgrades or downgrades) contained the error.
        side: VersionSide,
        /// Human-readable description of the problem.
        detail: String,
    },

    /// The instruction list contained a tuple whose tag atom is not
    /// recognised as a low-level instruction. Callers may choose to
    /// skip and continue or fail hard.
    #[error("unknown instruction tag: {tag:?}")]
    UnknownInstructionTag {
        /// The atom at position 0 of the tuple (or the bare atom itself).
        tag: String,
    },

    /// A tag that is recognised by `systools_rc:check_op/1` as a valid
    /// action-level instruction appeared in a relup script. These tags
    /// (`restart`, `reboot`) are accepted at the `install_release/2`
    /// second-arg level but are never evaluated by
    /// `release_handler_1:eval/2` -- they are not script instructions.
    ///
    /// Distinct from [`RelupError::UnknownInstructionTag`] so callers can tell
    /// "completely unknown tag" (potential OTP-version drift or malformed
    /// input) from "recognised tag at the wrong layer" (likely a mis-shaped
    /// script or the wrong erly crate for the job).
    #[error("action-level instruction {tag:?} cannot appear in a relup script: {reason}")]
    UnsupportedInScript {
        /// The offending tag (e.g. `"restart"`, `"reboot"`).
        tag: String,
        /// Human-readable explanation of why the tag is rejected here, citing
        /// the OTP functions that accept vs. decline it.
        reason: &'static str,
    },

    /// A recognised instruction tag appeared with a tuple arity that
    /// does not match any of the documented forms.
    #[error(
        "unsupported instruction shape: tag={tag:?} expected arity in {expected_arities:?}, got {actual_arity}"
    )]
    UnsupportedInstructionShape {
        /// The instruction tag.
        tag: String,
        /// Every arity that would make the instruction valid. Some relup
        /// instructions accept more than one tuple shape, so all valid
        /// arities are reported.
        expected_arities: &'static [u8],
        /// The actual tuple arity received.
        actual_arity: usize,
    },

    /// A field within a recognised instruction contained a term that
    /// could not be decoded as the expected type.
    #[error("bad instruction field: {tag}.{field}: {detail}")]
    BadInstructionField {
        /// The instruction tag (e.g. `"load"`, `"suspend"`).
        tag: &'static str,
        /// The field name within the instruction.
        field: &'static str,
        /// Human-readable description of what was wrong.
        detail: String,
    },

    /// A recognised appup **high-level** instruction tag appeared in a
    /// relup context. High-level instructions must be translated by
    /// `systools:make_relup` before the relup is written; finding one
    /// here indicates the build pipeline bypassed `systools`.
    ///
    /// Distinct from [`RelupError::UnknownInstructionTag`] to give callers a clear
    /// diagnostic for this specific failure mode.
    #[error("high-level appup instruction in relup: {tag:?}")]
    HighLevelInstructionInRelup {
        /// The offending tag (one of: `update`, `load_module`, `add_module`,
        /// `delete_module`, `add_application`, `remove_application`,
        /// `restart_application`).
        tag: String,
    },

    /// The input term had a different shape than expected at some
    /// structural position (e.g. expected a tuple, found an integer).
    ///
    /// This is a term-shape error, independent of how the term arrived:
    /// it fires the same way whether the input was decoded from ETF bytes
    /// or parsed from `.relup` source text.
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
                write!(f, "upgrades (element 2) is not a list")
            }
            ToplevelDetail::DowngradesNotList => {
                write!(f, "downgrades (element 3) is not a list")
            }
        }
    }
}

/// Error returned by [`super::print_relup`] and
/// [`super::print_low_level_instruction`] when the value contains a
/// [`erly_etf::Term`] variant that cannot be rendered as valid Erlang
/// source syntax (Pid, Port, Reference, NewFun, NativeRecord), or a
/// noncanonical `BigInt` that would silently change variant on re-parse.
/// Terms read from source (atoms, integers, floats, lists, tuples,
/// binaries, maps, bitstrings, external funs) print and round-trip.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("term variant cannot be printed as Erlang source: {type_name}")]
pub struct PrintError {
    /// The name of the `erly_etf::Term` variant that could not be printed.
    pub type_name: &'static str,
}

/// Which direction of the relup a version or script entry error occurred in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionSide {
    /// The upgrades list (`[{UpFromVsn, Descr, Instructions}]`).
    Up,
    /// The downgrades list (`[{DownToVsn, Descr, Instructions}]`).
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
