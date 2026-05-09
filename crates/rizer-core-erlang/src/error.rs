//! Error type for `rizer-core-erlang`.
//!
//! All variants surface structural problems discovered in the input term.
//! No variant panics; every decode failure is an `Err` value.

use thiserror::Error;

/// Errors returned by [`crate::from_term`].
///
/// Four variants correspond to the four distinct failure modes the crate can
/// encounter at v0.1 (ETF-only ingestion). Each variant is reachable via
/// tests in `tests/unit.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum CoreErlangError {
    /// The top-level term is not the canonical `c_module` 6-tuple
    /// `{c_module, Anno, Name, Exports, Attrs, Defs}`.
    #[error("top-level term is not a c_module 6-tuple")]
    NotCoreModule,

    /// A cerl tree node has the wrong tag, wrong arity, or an unexpected
    /// shape. The `node` field names the record (e.g. `"c_apply"`); `detail`
    /// describes what was wrong.
    #[error("bad cerl node shape for {node}: {detail}")]
    BadShape {
        /// The name of the cerl record that was malformed (e.g. `"c_apply"`).
        node: &'static str,
        /// Human-readable description of what was wrong.
        detail: String,
    },

    /// A literal-term slot expected to carry an atom (e.g. module name)
    /// carried a different term type.
    #[error("expected a literal atom in this position")]
    NotLiteralAtom,

    /// The `is_pat` field on `c_map` carries a non-boolean value. This is a
    /// structural invariant in cerl; surfacing it explicitly is load-bearing
    /// for downstream pattern-vs-expression analysis.
    #[error("expected boolean in field {field} but found a non-boolean value")]
    NotBoolean {
        /// The field name that carried the non-boolean value (e.g. `"is_pat"`).
        field: &'static str,
    },
}
