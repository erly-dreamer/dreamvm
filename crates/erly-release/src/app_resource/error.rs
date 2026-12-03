//! Error types for `erly-release`'s `app_resource` codec.
//!
//! All variants surface structural problems in the input term or source bytes.
//! `SourceParse` carries a source-position diagnostic from `erly_etf::consult`
//! when the input cannot be parsed as an Erlang term at all; the remaining
//! variants describe property-shape problems in an otherwise-valid term.

use thiserror::Error;

pub use erly_etf::TermDescription;

/// Error returned by [`super::from_term`] and [`super::from_source_bytes`]
/// when the input does not conform to the `.app` resource grammar.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AppResourceError {
    /// The top-level term is not the canonical 3-tuple
    /// `{application, Name, Properties}`.
    #[error("top-level term is not the canonical {{application, Name, Properties}} 3-tuple: {got}")]
    NotApplicationTuple {
        /// Description of what was found instead.
        got: TermDescription,
    },

    /// The application name slot is not an atom.
    #[error("application name is not an atom: {got}")]
    NameNotAtom {
        /// Description of what was found instead.
        got: TermDescription,
    },

    /// The properties slot is not a proper list.
    #[error("properties slot is not a proper list: {got}")]
    PropertiesNotList {
        /// Description of what was found instead.
        got: TermDescription,
    },

    /// A property entry is not a `{Key, Value}` 2-tuple, or its key is
    /// not an atom.
    #[error("property entry is not a {{Key, Value}} 2-tuple with an atom key: {got}")]
    PropertyNotKeyValue {
        /// Description of what was found instead: either the entry that
        /// should have been a 2-tuple, or the non-atom key.
        got: TermDescription,
    },

    /// A typed property's value has the wrong shape.
    #[error("property {property} has wrong value shape: {detail} (got {got})")]
    PropertyValueShape {
        /// The property key whose value was rejected (e.g. `"modules"`).
        property: &'static str,
        /// Human-readable description of what the property's value should
        /// have been. The offending shape lives in `got`.
        detail: &'static str,
        /// Description of the offending term's shape.
        got: TermDescription,
    },

    /// Source-level parse error from `erly_etf::consult`.
    ///
    /// Carries the typed [`erly_etf::consult::ParseError`] so the source
    /// position and parser diagnostic remain inspectable and the error
    /// source chain stays intact (callers can downcast).
    #[error("source-text parse error: {source}")]
    SourceParse {
        /// The typed parse error from `erly_etf::consult` (line/column preserved).
        #[source]
        source: erly_etf::consult::ParseError,
    },
}
