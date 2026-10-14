//! Owned target and result vocabulary for same-process BEAM application.
//!
//! This module carries detached values only. Admission, execution, parking and
//! completion transport belong to the runtime owners.

use dreamvm_term::OwnedTerm;
use erly_symbols::Atom;

/// Why a process-owned BEAM application did not return normally.
#[derive(Debug)]
pub enum ProcessApplyError {
    /// The process or VM closed before the operation completed.
    Closed,
    /// The target module or exported function is unavailable.
    Unavailable,
    /// Arguments cannot be installed into the applying VM.
    Arguments,
    /// Original process storage could not admit this operation.
    Resources,
    /// A caught BEAM exception preserves its exact class, reason and stack.
    Exception {
        /// The BEAM exception class.
        class: Atom,
        /// The exception's original reason.
        reason: OwnedTerm,
        /// The exception's BEAM stacktrace.
        stacktrace: OwnedTerm,
    },
}

impl std::fmt::Display for ProcessApplyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Closed => formatter.write_str("applying process closed"),
            Self::Unavailable => formatter.write_str("BEAM target unavailable"),
            Self::Arguments => formatter.write_str("BEAM arguments rejected"),
            Self::Resources => formatter.write_str("process apply storage unavailable"),
            Self::Exception { class, .. } => write!(formatter, "BEAM {class:?} exception"),
        }
    }
}

impl std::error::Error for ProcessApplyError {}

/// A destination-owned result, independent of the applying resident heap.
#[doc(hidden)]
pub type ProcessApplyResult = Result<OwnedTerm, ProcessApplyError>;

/// Owned inputs for one same-process application. The scheduler retains these
/// through source-preserving admission refusal, then parks the original host.
#[doc(hidden)]
#[derive(Debug)]
pub enum ProcessApplyTarget {
    /// A loaded exported function.
    Mfa {
        /// Module containing the exported function.
        module: Atom,
        /// Exported function to enter.
        function: Atom,
    },
    /// The original owned fun, interpreted by ordinary `erlang:apply/2`.
    Fun(OwnedTerm),
}
