//! Error type for the lock-file parsers.
//!
//! All variants carry enough context for a caller to locate the problem
//! in the source file. Parsers never panic on user-supplied input; every
//! structural problem surfaces as one of these variants.

use thiserror::Error;

pub use super::mix::MixSyntaxError;
pub use erly_etf::TermDescription;

/// Error returned by [`super::parse_rebar_lock`] and [`super::parse_mix_lock`]
/// when the input does not conform to the expected lock-file grammar.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum LockfileError {
    /// rebar.lock: the top-level term is neither the `{Vsn, [Deps]}`
    /// 2-tuple nor a bare dep-list. The `got` field describes what was
    /// found instead.
    #[error("rebar.lock: top-level term is not the canonical {{Vsn, [Deps]}} 2-tuple; got {got}")]
    NotLockfileTuple {
        /// Description of the actual top-level term that was found.
        got: TermDescription,
    },

    /// rebar.lock: a dep entry is not a valid `{Name, Source, Level}` 3-tuple
    /// or its source field is structurally malformed.
    #[error("rebar.lock: bad dep entry: {detail}")]
    BadDepEntry {
        /// Human-readable description of the structural problem.
        detail: String,
    },

    /// mix.lock: the top-level shape is not an Elixir map literal (`%{ ... }`).
    #[error("mix.lock: top-level shape is not a map literal: {detail}")]
    NotMixMap {
        /// Human-readable description of what was found instead of a map.
        detail: String,
    },

    /// mix.lock: a map entry's value is not a recognised tuple shape.
    #[error("mix.lock: bad entry for {name:?}: {detail}")]
    BadMixEntry {
        /// The map key (package name) of the offending entry.
        name: String,
        /// Human-readable description of the structural problem.
        detail: String,
    },

    #[error("rebar.lock parse error: {source}")]
    RebarParse {
        /// The structured consult parse error, including source position and kind.
        #[source]
        source: erly_etf::consult::ParseError,
    },

    /// mix.lock: the bytes are not valid UTF-8. The typed
    /// [`std::str::Utf8Error`] is preserved so callers can locate the
    /// offending byte offset.
    #[error("mix.lock is not valid UTF-8: {source}")]
    MixUtf8 {
        /// The underlying UTF-8 decode failure.
        #[source]
        source: std::str::Utf8Error,
    },

    /// mix.lock: lexical/structural syntax error in the Elixir map literal.
    #[error("mix.lock syntax error: {source}")]
    MixSyntax {
        /// The syntax error recovered by the pure-Rust `mix.lock` parser.
        #[source]
        source: MixSyntaxError,
    },
}
