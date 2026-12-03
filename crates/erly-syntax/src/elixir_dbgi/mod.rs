//! Decode Elixir compiled debug-info (`Dbgi`) chunks.
//!
//! Reads the `{:elixir_v1, Map, Specs}` tuple that
//! `erly_beam::DebugInfo::Elixir { version, metadata, specs }`
//! surfaces and lifts it into a typed [`ElixirDbgi`] value: module name,
//! function and macro definitions (with per-clause args, guards, and body
//! as raw [`erly_etf::Term`] values), module attributes, struct definition,
//! type annotations, specs, and callbacks.
//!
//! ## Quick start
//!
//! Build the metadata and specs terms with [`erly_etf::Term`] values (for
//! example from `erly-beam`'s `DebugInfo::Elixir` payload) and call
//! [`parse_module`]:
//!
//! ```
//! use erly_syntax::elixir_dbgi::parse_module;
//! use erly_etf::Term;
//! use erly_symbols::Atom;
//!
//! // A minimal Elixir Dbgi metadata map: the four required keys, all empty.
//! let metadata = Term::Map(vec![
//!     (Term::Atom(Atom::known("module")), Term::Atom(Atom::known("Elixir.MyApp"))),
//!     (Term::Atom(Atom::known("definitions")), Term::Nil),
//!     (Term::Atom(Atom::known("attributes")), Term::Nil),
//!     (Term::Atom(Atom::known("compile_opts")), Term::Nil),
//! ]);
//! let specs = Term::Nil;
//!
//! let dbgi = parse_module(metadata, specs, Atom::known("elixir_v1")).unwrap();
//!
//! assert_eq!(dbgi.module.as_str(), "Elixir.MyApp");
//! assert!(dbgi.definitions.is_empty());
//! assert!(dbgi.specs.is_empty());
//! ```
//!
//! ## Background
//!
//! The `Dbgi` chunk is what the Elixir compiler writes into a `.beam` file
//! to record everything a tool (compiler, dialyzer, language server) needs
//! to know about a module beyond the executable bytecode: definitions,
//! attributes, struct shape, and typespecs. Erlang modules carry the same
//! kind of data as abstract forms (beam_lib's `abstract_code` selector
//! reads them from the `Abst` chunk or the `Dbgi` debug-info backend);
//! Elixir reuses the `Dbgi` chunk with its own `:elixir_v1` envelope.
//! This crate turns that envelope into Rust types you can walk without a
//! BEAM running.
//!
//! ## Main entry points
//!
//! - [`parse_module`] - decode a `{:elixir_v1, Map, Specs}` metadata and
//!   specs pair into an [`ElixirDbgi`].
//! - [`probe`] - cheap check for whether a metadata term looks like an
//!   Elixir Dbgi map, before paying for a full decode.
//! - [`ElixirDbgi`] - the typed result retaining the modeled metadata
//!   and specs fields (unmodeled map entries are not kept).
//! - [`DbgiError`] - typed errors for unknown versions, missing keys,
//!   unexpected shapes, and invalid UTF-8.
//!
//! ## Related crates
//!
//! - `erly-beam` - reads the BEAM IFF container and surfaces the
//!   `Dbgi` chunk as `DebugInfo::Elixir { version, metadata, specs }`;
//!   this crate decodes those fields.
//! - [`erly_etf`] - decodes the external term format bytes the chunk
//!   payload is stored in. [`parse_module`] takes already-decoded
//!   [`erly_etf::Term`] values.
//! - [`erly_symbols`] - the [`erly_symbols::Atom`] type carried by module,
//!   function, and field names.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads. [`parse_module`] takes owned
//! [`erly_etf::Term`] values and returns an owned [`ElixirDbgi`].
//!
//! The decoder recognises the `:elixir_v1` version only; any other version
//! surfaces as [`DbgiError::UnknownVersion`] with the raw metadata preserved
//! so forward-compatible tooling can inspect it. Clause bodies, argument
//! patterns, guard sequences, and typespec expressions are carried as raw
//! [`erly_etf::Term`] values rather than parsed expression trees; walk the
//! terms directly when you need their internals.

mod decode_helpers;
mod error;
mod parse;
mod types;

// The term vocabulary this crate hands back: `ElixirDbgi::impls` and the
// raw metadata fields carry `Term`s, and every function / behaviour name
// is an `Atom`.
pub use erly_etf::Term;
pub use erly_symbols::Atom;

pub use error::{DbgiError, TermDescription};
pub use parse::{parse_module, probe};
pub use types::{
    AfterVerifyEntry, Attribute, Callback, Clause, Definition, DefinitionKind, DeprecatedEntry,
    ElixirDbgi, FunArity, Spec, StructDef, StructField, TypeDef, TypeVisibility,
};
