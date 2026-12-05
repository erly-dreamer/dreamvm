//! Build a typed index of an Elixir module's `@spec`, `@type`,
//! `@typep`, `@opaque`, `@callback`, and `@macrocallback` declarations.
//!
//! ## Quick start
//!
//! Pass an [`crate::elixir_dbgi::ElixirDbgi`] (produced by
//! [`crate::elixir_dbgi::parse_module`]) to [`parse`] and get back a
//! typed [`crate::spec::SpecDb`]:
//!
//! ```
//! use erly_syntax::elixir_dbgi::parse_module;
//! use erly_syntax::elixir_spec::parse;
//! use erly_etf::Term;
//! use erly_symbols::Atom;
//!
//! // Minimal Elixir Dbgi metadata: a module with no definitions,
//! // attributes, or compile options.
//! let metadata = Term::Map(vec![
//!     (Term::Atom(Atom::known("module")), Term::Atom(Atom::known("Elixir.MyApp"))),
//!     (Term::Atom(Atom::known("definitions")), Term::Nil),
//!     (Term::Atom(Atom::known("attributes")), Term::Nil),
//!     (Term::Atom(Atom::known("compile_opts")), Term::Nil),
//! ]);
//!
//! let dbgi = parse_module(metadata, Term::Nil, Atom::known("elixir_v1")).unwrap();
//! let db = parse(&dbgi).unwrap();
//!
//! assert!(db.specs.is_empty());
//! assert!(db.types.is_empty());
//! assert!(db.callbacks.is_empty());
//! ```
//!
//! ## Background
//!
//! Elixir compiles `@spec`, `@type`, `@opaque`, and `@callback`
//! declarations to the same Erlang abstract-form typespec grammar that
//! `-spec`, `-type`, `-opaque`, and `-callback` produce. The grammar is
//! shared, so a single parser (in `erly_syntax::erl_ast`) handles both. This
//! crate is the bridge: it takes the raw type-expression terms surfaced
//! by `crate::elixir_dbgi`, hands each to `erly_syntax::erl_ast`, and assembles
//! the results into the same [`crate::spec::SpecDb`] shape `erly_syntax::spec`
//! builds from an Erlang module's abstract code.
//!
//! ## Main entry points
//!
//! - [`parse`] - walk an [`crate::elixir_dbgi::ElixirDbgi`] and build a
//!   typed [`crate::spec::SpecDb`] from its `specs`, `types`, and
//!   `callbacks`.
//! - [`ElixirSpecError`] - typed error returned when a body fails to
//!   parse or does not match an expected shape.
//! - [`TermDescription`] - structural description of the term that
//!   caused an [`ElixirSpecError::UnexpectedShape`]; re-exported from
//!   `erly-etf` so callers can pattern-match without adding it as a
//!   direct dependency.
//!
//! ## Related crates
//!
//! - `crate::elixir_dbgi` - decodes the `Dbgi` chunk of an Elixir `.beam`
//!   file into the [`crate::elixir_dbgi::ElixirDbgi`] this crate consumes.
//! - `erly_syntax::spec` - owns the output [`crate::spec::SpecDb`] type and builds
//!   the same shape from an Erlang module's abstract code.
//! - `erly_syntax::erl_ast` - the shared typespec parser (`parse_function_type`,
//!   `parse_type_expr`) that every type expression is routed through.
//! - `erly-etf` - the [`erly_etf::Term`] values `crate::elixir_dbgi`
//!   surfaces and that this crate inspects.
//!
//! ## Runtime stance and limitations
//!
//! Sans-io: no sockets, no runtime, no threads. [`parse`] borrows the
//! input [`crate::elixir_dbgi::ElixirDbgi`] and returns an owned
//! [`crate::spec::SpecDb`].
//!
//! The decoder fails loud. A type expression that does not parse
//! surfaces as [`ElixirSpecError::ParseFailed`] naming the declaration
//! key and, when the failure is tied to one clause, its position, with
//! the underlying `erl_ast` parse error as its source; an unexpected
//! list or arity shape surfaces as [`ElixirSpecError::UnexpectedShape`]
//! carrying a [`TermDescription`] of the offending term. There is no
//! fallback to `any()` or `nil` for forms the parser does not recognise.

mod adapter;
mod error;

pub use adapter::parse;
pub use error::ElixirSpecError;

// Re-export so callers do not need a separate erly-etf import for the
// diagnostic type that appears in ElixirSpecError::UnexpectedShape.
pub use erly_etf::TermDescription;

// `parse` takes an `ElixirDbgi` and hands back a `SpecDb`, and
// `ElixirSpecError::ParseFailed` sources the abstract-format parser's
// error. All three are things this crate hands a caller.
//
// `ParseError` is aliased to the format it belongs to, following
// `erly-release` (`project_lock`) and the release-artifact modules: a bare
// `ParseError` at this root would read as "the Elixir spec failed to
// parse", when what failed is the Erlang abstract format underneath it.
pub use crate::elixir_dbgi::ElixirDbgi;
pub use crate::erl_ast::ParseError as ErlAstParseError;
pub use crate::spec::SpecDb;
