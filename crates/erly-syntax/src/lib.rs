//! Pure-Rust, sans-I/O BEAM ASTs, Core Erlang, specs, EDoc, behaviours,
//! dialects, Elixir `Dbgi` / `@spec`, Gleam `.cache`, and structural `.beam`
//! diffing.
//!
//! `erly-syntax` consolidates Erlang and Core Erlang syntax trees, `-spec`/`@spec`
//! views, OTP behaviours, Elixir `Dbgi` metadata, Gleam `.cache` module
//! interfaces, and structural `.beam` diffing in a pure-Rust, sans-I/O crate.
//!
//! ## Modules and feature flags
//!
//! - [`dialect`] *(always available)*: cross-dialect rendering (`Erlang`,
//!   `Elixir`, `Gleam`) of BEAM atoms, modules, functions, MFAs, PIDs, ports,
//!   references, and ETF terms. Optional `serde` derives on [`Dialect`] are
//!   gated on `feature = "serde"`.
//! - `erl_ast`, `core_erlang`, `erl_rewrite`, `spec`, `edoc`, `childspec`,
//!   `behaviours` *(enabled by default via `feature = "erlang"`)*: Erlang
//!   abstract-form AST, Core Erlang IR, AST rewrite passes, `-spec`/`-type`
//!   views, legacy EDoc scanner, supervisor childspec extractor, and OTP
//!   behaviour validation.
//! - `beam_diff` *(opt-in via `feature = "beam-diff"`)*: structural diff over
//!   two compiled `.beam` modules.
//! - `elixir_dbgi`, `elixir_spec` *(opt-in via `feature = "elixir"`)*: Elixir
//!   `Dbgi` `:elixir_v1` metadata and `@spec`/`@type`/`@callback` views.
//! - `gleam_cache` *(opt-in via `feature = "gleam"`)*: Gleam 1.19+ `bitcode`
//!   `.cache` module interface reader/writer.

#![forbid(unsafe_code)]
#![warn(missing_docs)]
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

#[cfg(feature = "beam-diff")]
pub mod beam_diff;
#[cfg(feature = "erlang")]
pub mod behaviours;
#[cfg(feature = "erlang")]
pub mod childspec;
#[cfg(feature = "erlang")]
pub mod core_erlang;
pub mod dialect;
#[cfg(feature = "erlang")]
pub mod edoc;
#[cfg(feature = "elixir")]
pub mod elixir_dbgi;
#[cfg(feature = "elixir")]
pub mod elixir_spec;
#[cfg(feature = "erlang")]
pub mod erl_ast;
#[cfg(feature = "erlang")]
pub mod erl_rewrite;
#[cfg(feature = "gleam")]
pub mod gleam_cache;
#[cfg(feature = "erlang")]
mod nesting;
#[cfg(feature = "erlang")]
pub mod spec;

pub use dialect::Dialect;
#[cfg(feature = "erlang")]
pub use erl_ast::{Form, Module, parse_form, parse_forms, print_form, print_module};
#[cfg(feature = "erlang")]
pub use nesting::{MAX_LIST_LENGTH, MAX_NESTING_DEPTH, READER_STACK_SIZE};
