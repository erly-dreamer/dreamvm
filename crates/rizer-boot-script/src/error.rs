//! Error types for `rizer-boot-script`.
//!
//! All variants surface structural problems in the input term or bytes.
//! `DecodeBytes` carries a byte-boundary parse failure from `rizer-etf`
//! when the input cannot be decoded as an ETF term at all; the remaining
//! variants describe shape problems in an otherwise-valid term.

use thiserror::Error;

pub use rizer_etf::TermDescription;

/// Error returned by [`crate::parse_bytes`] and [`crate::from_term`]
/// when the input does not conform to the `.boot` file grammar.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BootScriptError {
    /// Top-level term is not the canonical
    /// `{script, {Name, Vsn}, Instructions}` 3-tuple.
    #[error(
        "top-level term is not the canonical {{script, {{Name, Vsn}}, Instructions}} 3-tuple: {got}"
    )]
    NotScriptTuple {
        /// Description of what was found instead.
        got: TermDescription,
    },

    /// The `{Name, Vsn}` identifier pair is malformed
    /// (not a 2-tuple, or one of the slots is not a string).
    #[error("malformed {{Name, Vsn}} identifier: {detail}")]
    BadIdentifier {
        /// Human-readable detail about which slot is wrong.
        detail: &'static str,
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
        tag: rizer_symbols::Atom,
    },

    /// An instruction's payload has the wrong shape for its tag
    /// (e.g. `primLoad` payload is not a list of atoms;
    /// `kernelProcess` MFA is not a 3-tuple).
    #[error("instruction `{tag}` has wrong payload shape: {got}")]
    InstructionShape {
        /// The instruction tag whose payload was rejected.
        tag: &'static str,
        /// Description of the actual payload shape.
        got: TermDescription,
    },

    /// ETF decode failed at the byte boundary.
    ///
    /// Only fires from [`crate::parse_bytes`].
    #[error("ETF decode error: {0}")]
    DecodeBytes(rizer_etf::DecodeError),

    /// An embedded atom failed `Atom::from_utf8` validation
    /// (length cap or invalid UTF-8).
    #[error("invalid atom: {0}")]
    BadAtom(rizer_symbols::AtomError),
}
