//! Typed error enum for rewrite passes.

use std::fmt;

use rizer_erl_ast::Anno;
use rizer_symbols::FunctionRef;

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
    /// `Uninstrument` would have produced a clause body of length 0
    /// because every expression in the body was a call to the
    /// configured bump `M:F`. This happens when the user's original
    /// source legitimately calls the same `M:F` chosen as the bump
    /// callee, so structural removal cannot distinguish "bump call we
    /// inserted" from "call the user wrote." Refusing rather than
    /// silently producing an `ok`-atom body preserves the source-
    /// equivalent semantics the pass is meant to guarantee. The
    /// consumer's resolution is to pick a bump `M:F` unlikely to
    /// collide (the scope doc names this as the consumer's
    /// responsibility).
    BumpCallCollision {
        /// The function in which the collision was detected.
        ///
        /// Boxed to keep `RewriteError` under the
        /// `clippy::result_large_err` 128-byte threshold;
        /// `FunctionRef` carries a `ModuleRef` enum that pushes
        /// the inline variant size to 136 bytes otherwise.
        function: Box<FunctionRef>,
        /// Source position of the clause whose body went empty.
        anno: Anno,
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
            RewriteError::BumpCallCollision { function, anno } => {
                write!(
                    f,
                    "pass `Uninstrument` at {anno}: every expression in a clause body of \
                     {function} was a call to the configured bump M:F; the user's source \
                     calls the same M:F. Pick a bump M:F unlikely to collide."
                )
            }
        }
    }
}

impl std::error::Error for RewriteError {}
