//! Read compiler metadata as syntax trees and type declarations in Rust.
//!
//! Erlang can save its abstract syntax tree (AST) in a compiled module's
//! debug information. A top-level declaration, called a *form*, arrives as
//! an Erlang term. The default `erlang` feature lets a tool read that term
//! and print a declaration without loading the module into a VM.
//!
//! ```rust
//! # #[cfg(feature = "erlang")] {
//! use erly_syntax::erl_ast::{Atom, Term};
//! use erly_syntax::{parse_form, print_form};
//!
//! let form = Term::Tuple(vec![
//!     Term::Atom(Atom::known("attribute")),
//!     Term::SmallInteger(1),
//!     Term::Atom(Atom::known("module")),
//!     Term::Atom(Atom::known("inventory")),
//! ]);
//! let declaration = parse_form(form).unwrap();
//! assert_eq!(print_form(&declaration).trim_end(), "-module(inventory).");
//! # }
//! ```
//!
//! Here the source line and the module name came from the compiler tuple.
//! For a whole module, pass the bare list of forms from the debug information
//! to `parse_forms`, then use `print_module` to render it.
//!
//! ## Compiler inputs and language features
//!
//! - `erl_ast` models abstract forms and `erl_rewrite` transforms them.
//!   `core_erlang` models the compiler's lower-level Core Erlang representation.
//!   The default `erlang` feature also includes `spec` for type declarations,
//!   `behaviours` for callback contracts, `childspec` for supervisor child
//!   specifications, and `edoc` for documentation comments.
//! - Enable `elixir` for `elixir_dbgi`, which reads Elixir's `:elixir_v1`
//!   debug metadata from the `Dbgi` chunk, and `elixir_spec` for typespecs.
//! - Enable `gleam` for `gleam_cache`, which reads and writes the module
//!   interfaces stored in Gleam's bitcode-format `.cache` files.
//! - Enable `beam-diff` for `beam_diff` to compare compiled modules.
//!   [`dialect`] is always available to render terms and names for Erlang,
//!   Elixir, and Gleam readers.
//!
//! All parsers work on data supplied by the caller. For an editable concrete
//! syntax tree built from source text, see the companion erly-source crate.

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
