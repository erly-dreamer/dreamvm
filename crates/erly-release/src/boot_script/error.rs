//! Error types for `erly_release::boot_script`.
//!
//! All variants surface structural problems in the input term or bytes.
//! `DecodeBytes` carries a byte-boundary parse failure from `erly-etf`
//! when the input cannot be decoded as an ETF term at all; the remaining
//! variants describe shape problems in an otherwise-valid term.

use thiserror::Error;

pub use erly_etf::TermDescription;

/// Error returned by [`super::parse_bytes`] and [`super::from_term`]
/// when the input does not conform to the `.boot` file grammar.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BootScriptError {
    /// Top-level term is not the canonical
    /// `{script, {Name, Vsn}, Instructions}` 3-tuple.
    ///
    /// `got` describes the whole input term when it is not a 3-tuple, and
    /// the 3-tuple's first element when that element is not the atom
    /// `script`.
    #[error(
        "top-level term is not the canonical {{script, {{Name, Vsn}}, Instructions}} 3-tuple: {got}"
    )]
    NotScriptTuple {
        /// Description of what was found instead.
        got: TermDescription,
    },

    /// The `{Name, Vsn}` identifier pair is malformed
    /// (not a 2-tuple, or one of the slots is not a string).
    #[error("malformed {{Name, Vsn}} identifier: {detail} (got {got})")]
    BadIdentifier {
        /// Human-readable detail about which slot is wrong.
        detail: &'static str,
        /// Description of the offending term's shape.
        got: TermDescription,
    },

    /// The instructions slot is not a proper list.
    #[error("instructions slot is not a proper list: {got}")]
    InstructionsNotList {
        /// Description of what was found instead.
        got: TermDescription,
    },

    /// An instruction tag tuple's tag is not in the closed set
    /// `init.erl::eval_script` accepts.
    #[error("unknown instruction tag: `{tag}`")]
    UnknownInstruction {
        /// The unrecognised tag atom.
        tag: erly_symbols::Atom,
    },

    /// An instruction's payload has the wrong shape for its tag
    /// (e.g. `primLoad` payload is not a list of atoms;
    /// `kernelProcess` MFA is not a 3-tuple).
    #[error("instruction `{tag}` has wrong payload shape ({field}): {got}")]
    InstructionShape {
        /// The instruction tag whose payload was rejected.
        tag: &'static str,
        /// The payload slot that was rejected, when one is identifiable
        /// (`tag`, `payload`, `entry`, `server`, `mfa`, `mfa module`,
        /// `mfa function`, `mfa args`); `instruction` for a term that is
        /// not an instruction tuple at all.
        field: &'static str,
        /// Description of the actual payload shape.
        got: TermDescription,
    },

    /// ETF decode failed at the byte boundary.
    ///
    /// Only fires from [`super::parse_bytes`].
    #[error("ETF decode error: {0}")]
    DecodeBytes(erly_etf::DecodeError),
}
