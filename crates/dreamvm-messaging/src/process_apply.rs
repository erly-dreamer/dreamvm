//! Owned target and result vocabulary for same-process BEAM application.
//!
//! This module carries detached values only. Admission, execution, parking and
//! completion transport belong to the runtime owners.

use dreamvm_term::OwnedTerm;
use erly_symbols::Atom;

/// Owned arguments awaiting admission into the original process heap.
///
/// An encoded source must produce a proper list of the declared arity. The
/// scheduler seals it outside resident loans, then qualifies and projects that
/// list under the same original heap authority as independently owned terms.
/// Keeping the source Send-safe also permits native-only callers to retain it
/// until the runtime reports that interpreted execution is unavailable.
#[doc(hidden)]
pub enum ProcessApplyArguments {
    /// Independently owned arguments, never borrowed resident words.
    Owned(Vec<OwnedTerm>),
    /// One complete argument-list source, encoded by the destination runtime.
    Encoded {
        /// Expected proper-list length, checked before entering the callee.
        arity: usize,
        /// Original Rust value and its selected encoding implementation.
        source: dreamvm_nif::EncodeSource,
    },
    /// A caller-sealed recipe whose borrowed Rust source remains outside the VM.
    Prepared {
        /// Expected proper-list length, checked by the original heap installer.
        arity: usize,
        /// Inert custody of the exact owned roles and semantic recipe.
        recipe: Box<dreamvm_nif::EncodeRecipeTransfer>,
    },
    /// One sealed scalar that the scheduler imports through the ordinary
    /// owned-argument path. This is for resolver values already sealed as a
    /// scalar; unlike `Prepared`, the recipe is not an argument-list source.
    PreparedOne {
        /// Original scalar recipe in storage admitted before publication.
        recipe: Box<[dreamvm_nif::EncodeRecipeTransfer; 1]>,
    },
}

impl std::fmt::Debug for ProcessApplyArguments {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Owned(values) => formatter.debug_tuple("Owned").field(values).finish(),
            Self::Encoded { arity, source } => formatter
                .debug_struct("Encoded")
                .field("arity", arity)
                .field("source", source)
                .finish(),
            Self::Prepared { arity, .. } => formatter
                .debug_struct("Prepared")
                .field("arity", arity)
                .finish_non_exhaustive(),
            Self::PreparedOne { .. } => formatter
                .debug_struct("PreparedOne")
                .finish_non_exhaustive(),
        }
    }
}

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

/// Map an original-process application failure to a generated typed import.
///
/// # Panics
///
/// Panics if an exception carries a noncanonical runtime class.
#[doc(hidden)]
pub fn process_import_failure(
    failure: dreamvm_messaging::ProcessApplyError,
    registration: &dreamvm_nif::imports::BeamImportRegistration,
) -> dreamvm_nif::ImportError {
    use dreamvm_messaging::ProcessApplyError as Failure;
    match failure {
        Failure::Unavailable => dreamvm_nif::ImportError::Unavailable,
        Failure::Arguments => dreamvm_nif::ImportError::EncodingUnavailable,
        Failure::Exception {
            class,
            reason,
            stacktrace,
        } => {
            let class = if class == Atom::known("error") {
                dreamvm_nif::ExceptionClass::Error
            } else if class == Atom::known("exit") {
                dreamvm_nif::ExceptionClass::Exit
            } else {
                assert_eq!(
                    class,
                    Atom::known("throw"),
                    "canonical caught exception class"
                );
                dreamvm_nif::ExceptionClass::Throw
            };
            dreamvm_nif::imports::raised_import_error(
                dreamvm_nif::BeamException {
                    class,
                    reason,
                    stacktrace,
                },
                registration,
            )
        }
        failure => dreamvm_nif::ImportError::Dispatch {
            source: Box::new(failure),
        },
    }
}
