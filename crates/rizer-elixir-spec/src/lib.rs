//! Typed view over an Elixir module's `@spec` / `@type` / `@typep` /
//! `@opaque` / `@callback` / `@macrocallback` declarations.
//!
//! This is a thin adapter: it consumes the raw `Term` spec/type/callback
//! bodies that `rizer-elixir-dbgi` surfaces and produces a typed
//! `rizer_spec::SpecDb` by routing every type expression through
//! `rizer-erl-ast`'s existing typespec parser. No grammar is
//! reimplemented here.
//!
//! The decisive fact enabling the reuse: Elixir compiles
//! `@spec`/`@type`/`@callback` to the same Erlang abstract-form
//! typespec grammar that `-spec`/`-type`/`-callback` produce. The Elixir
//! compiler's `:elixir_erl` backend emits standard
//! `{attribute, Anno, spec|type|callback, ...}` forms; the grammar is
//! shared, so the parser is shared.
//!
//! # Entry point
//!
//! ```ignore
//! use rizer_elixir_spec::parse;
//! let db = parse(&dbgi)?;
//! ```
//!
//! # Error handling
//!
//! [`parse`] fails loud: an unparseable form returns a typed
//! [`ElixirSpecError`]. No `any()`/`nil` fabrication occurs; that is the
//! diarizer brittleness the resilience discipline rejects.
//!
//! # Deferred
//!
//! - `SpecDb::optional_callbacks` stays empty until `rizer-elixir-dbgi`
//!   surfaces the `:optional_callbacks` attribute cross-ref.
//! - `TypeDecl::params` is populated by walking `{var,...}` occurrences
//!   in the definition body in first-appearance order; declaration order
//!   is not preserved because `rizer-elixir-dbgi` does not retain the
//!   type-variable list from the absform.
//!
//! Layer 3 per ADR 0001. Sans-io per ADR 0002. See
//! `docs/crates/rizer-elixir-spec.md` for the full scope, performance
//! budget, and test strategy.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod adapter;
mod error;

pub use adapter::parse;
pub use error::ElixirSpecError;

// Re-export so callers do not need a separate rizer-etf import for the
// diagnostic type that appears in ElixirSpecError::UnexpectedShape.
pub use rizer_etf::TermDescription;
