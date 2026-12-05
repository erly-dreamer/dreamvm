//! Structural errors while decoding or rendering Core Erlang.

use thiserror::Error;

use erly_etf::TermDescription;

/// Errors returned by [`crate::core_erlang::from_term`] and
/// [`crate::core_erlang::render`].
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CoreErlangError {
    /// The top-level term is not the canonical `c_module` 6-tuple
    /// `{c_module, Anno, Name, Exports, Attrs, Defs}`.
    #[error("top-level term is not a c_module 6-tuple")]
    NotCoreModule,

    /// A node has an unexpected shape or a value has no supported Core
    /// text spelling in its position.
    #[error("bad cerl node shape for {node}: {detail}")]
    BadShape {
        /// The cerl record or text position where the error occurred.
        node: &'static str,
        /// Human-readable description of what was wrong.
        detail: String,
    },

    /// A literal-term slot expected to carry an atom (e.g. the module
    /// name) carried a different term type.
    #[error("expected a literal atom in this position, got {got}")]
    NotLiteralAtom {
        /// Description of the term that was seen instead.
        got: TermDescription,
    },

    /// The input nests cerl nodes deeper than
    /// [`MAX_NESTING_DEPTH`](crate::MAX_NESTING_DEPTH).
    #[error("cerl nodes nest deeper than the reader limit of {limit}")]
    NestingTooDeep {
        /// The nesting limit that was exceeded.
        limit: usize,
    },

    /// A boolean field (e.g. `c_map.is_pat`) carried a non-boolean value.
    /// The flag records whether the node appears in pattern position;
    /// each pair's `:=` / `=>` operator is a separate `c_map_pair.op`
    /// field. A non-boolean marker is rejected at decode time instead of
    /// silently coercing to a default.
    #[error("expected boolean in field {field} but found a non-boolean value")]
    NotBoolean {
        /// The field name that carried the non-boolean value (e.g. `"is_pat"`).
        field: &'static str,
    },
}
