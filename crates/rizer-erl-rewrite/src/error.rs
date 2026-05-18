//! Typed error enum for rewrite passes.

use std::fmt;

use rizer_erl_ast::Anno;

/// An error produced by a rewrite pass.
///
/// No `panic!` on user-supplied AST shapes; malformed inputs surface as
/// one of these variants so the caller can decide how to proceed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RewriteError {
    /// The AST violated an invariant the pass assumed (e.g.
    /// `RenumberForBranches` saw a malformed clause shape). Fatal;
    /// reaching here means an earlier pass produced a malformed `Module`.
    InvariantViolation {
        /// Name of the pass that detected the violation.
        pass: &'static str,
        /// Human-readable description of what was wrong.
        reason: String,
    },
    /// The pass encountered a construct it does not support at v0.1.
    UnsupportedConstruct {
        /// Name of the pass that detected the unsupported construct.
        pass: &'static str,
        /// Source position of the offending node.
        anno: Anno,
        /// Short static description of the construct kind.
        kind: &'static str,
    },
    /// The pass could not pick a target site unambiguously (e.g.
    /// `SpecificClauses` referenced a clause index out of range).
    AmbiguousSite {
        /// Name of the pass that detected the ambiguity.
        pass: &'static str,
        /// Source position of the offending node.
        anno: Anno,
        /// Human-readable description of the ambiguity.
        reason: String,
    },
}

impl fmt::Display for RewriteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RewriteError::InvariantViolation { pass, reason } => {
                write!(f, "pass `{pass}`: invariant violation: {reason}")
            }
            RewriteError::UnsupportedConstruct { pass, anno, kind } => {
                write!(f, "pass `{pass}` at {anno}: unsupported construct `{kind}`")
            }
            RewriteError::AmbiguousSite { pass, anno, reason } => {
                write!(f, "pass `{pass}` at {anno}: ambiguous site: {reason}")
            }
        }
    }
}

impl std::error::Error for RewriteError {}
