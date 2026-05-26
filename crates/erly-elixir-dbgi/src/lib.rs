//! Elixir compiled debug-info (`Dbgi`) decoder.
//!
//! Lifts the Elixir `Dbgi` chunk payload -- the `{:elixir_v1, Map, Specs}`
//! triple surfaced by
//! `erly_beam_format::DebugInfo::Elixir { version, metadata, specs }` --
//! into a typed [`ElixirDbgi`] value covering module name, function / macro
//! definitions (with per-clause args / guards / body as raw [`erly_etf::Term`]),
//! module attributes, struct definition, type annotations, specs, and
//! callbacks.
//!
//! Per the v0.1 scope: clause bodies, argument patterns, and guard sequences
//! surface as raw `Term`. Typed expression / pattern / guard trees are the
//! responsibility of a future `erly-elixir-expr` sibling. Spec / type / callback
//! expression trees are the responsibility of `erly-elixir-spec`.
//!
//! This crate is layer 2 per ADR 0001 (sibling of `erly-etf`,
//! `erly-beam-format`, and `erly-erl-ast`; same-layer DAGs are allowed per
//! ADR 0009). Per ADR 0002 it is sans-io: `parse_module` takes `Term` values
//! already decoded by `erly-etf` and produces an owned value.
//!
//! See `docs/crates/erly-elixir-dbgi.md` for scope, performance budget,
//! test strategy, and open questions.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod decode_helpers;
mod error;
mod parse;
mod types;

pub use error::{DbgiError, TermDescription};
pub use parse::{parse_module, probe};
pub use types::{
    AfterVerifyEntry, Attribute, Callback, Clause, Definition, DefinitionKind, DeprecatedEntry,
    ElixirDbgi, FunArity, Spec, StructDef, StructField, TypeDef, TypeVisibility,
};
