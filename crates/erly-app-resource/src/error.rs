//! Error types for `erly-app-resource`.
//!
//! All variants surface structural problems in the input term or source bytes.
//! `SourceParse` carries a source-position diagnostic from `erly-erl-term`
//! when the input cannot be parsed as an Erlang term at all; the remaining
//! variants describe property-shape problems in an otherwise-valid term.

use thiserror::Error;

/// Error returned by [`crate::from_term`] and [`crate::from_source_bytes`]
/// when the input does not conform to the `.app` resource grammar.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AppResourceError {
    /// The top-level term is not the canonical 3-tuple
    /// `{application, Name, Properties}`.
    #[error("top-level term is not the canonical {{application, Name, Properties}} 3-tuple")]
    NotApplicationTuple,

    /// The application name slot is not an atom.
    #[error("application name is not an atom")]
    NameNotAtom,

    /// The properties slot is not a proper list.
    #[error("properties slot is not a proper list")]
    PropertiesNotList,

    /// A property entry is not a `{{Key, Value}}` 2-tuple.
    #[error("property entry is not a {{Key, Value}} 2-tuple")]
    PropertyNotKeyValue,

    /// A typed property's value has the wrong shape.
    #[error("property {property} has wrong value shape: {detail}")]
    PropertyValueShape {
        /// The property key whose value was rejected (e.g. `"modules"`).
        property: &'static str,
        /// Human-readable description of what was wrong with the value.
        detail: String,
    },

    /// Source-level parse error from `erly-erl-term`.
    ///
    /// Carries the typed [`erly_erl_term::ParseError`] so the source
    /// position and parser diagnostic remain inspectable and the error
    /// source chain stays intact (callers can downcast).
    #[error("source-text parse error: {source}")]
    SourceParse {
        /// The typed parse error from erly-erl-term (line/column preserved).
        #[source]
        source: erly_erl_term::ParseError,
    },
}
