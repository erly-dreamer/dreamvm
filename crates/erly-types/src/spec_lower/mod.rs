//! Lower parsed Erlang type *syntax* into the `erly-types` *lattice*.
//!
//! Available under the `spec-lower` feature of `erly-types`.
//!
//! `erly-syntax` parses Erlang `-type` / `-opaque` / `-spec` / `-callback`
//! forms into a typed AST ([`erly_syntax::erl_ast::TypeExpr`]) and
//! collects a module's forms into a [`erly_syntax::spec::SpecDb`]. This
//! module is the next step: it walks those shapes into [`Type`] values in
//! a caller-supplied [`TypeCtx`], where you can subtype, intersect, and
//! reason about them programmatically.
//!
//! ## Quick start
//!
//! ```
//! use erly_syntax::erl_ast::{Anno, TypeExpr};
//! use erly_types::spec_lower::{lower_type_expr, TypeParamScope};
//! use erly_symbols::Atom;
//! use erly_types::TypeCtx;
//!
//! let ctx = TypeCtx::new();
//! let scope = TypeParamScope::new();
//!
//! // Lower the Erlang type `integer()` into the lattice.
//! let expr = TypeExpr::Call {
//!     module: None,
//!     name: Atom::known("integer"),
//!     args: vec![],
//!     anno: Anno::default(),
//! };
//! let ty = lower_type_expr(&ctx, &expr, &scope);
//!
//! assert_eq!(ty, ctx.integer());
//! ```
//!
//! ## Background
//!
//! Erlang modules declare types (`-type name(...) :: ...`, `-opaque`) and
//! function contracts (`-spec f(...) -> ...`, `-callback`) in a type-
//! expression grammar: unions, ranges, tuples, maps, lists, function
//! types, and calls to built-in or user-defined types. `erly-syntax`
//! parses that grammar into a [`TypeExpr`] tree;
//! this crate walks the tree one variant at a time and produces the
//! corresponding lattice node in the [`TypeCtx`].
//!
//! ## Main entry points
//!
//! - [`lower_type_expr`] walks a single [`TypeExpr`]
//!   into a lattice [`Type`], resolving type variables through a
//!   [`TypeParamScope`]. It has no enclosing-module context, so an
//!   unresolved local user-type reference widens to `any()`.
//! - [`lower_type_expr_in_module`] is the same walk keyed to an enclosing
//!   module: an unresolved local user-type reference stays *nominal* (a
//!   `user_type` ref over its [`erly_symbols::TypeRef`]) rather than
//!   widening to `any()`, so distinct user-types stay distinct. Use this
//!   when comparing types nominally (e.g. signature diffing).
//! - [`lower_spec_db`] lowers a whole module's [`SpecDb`]:
//!   it registers every `-type` / `-opaque` body into the ctx body table
//!   (so `user_type` / `opaque` references resolve), then lowers each
//!   `-spec` / `-callback` to a [`LoweredSpec`].
//!
//! ## Parametric polymorphism
//!
//! A lowered [`LoweredSpec`] can carry free type variables (lattice
//! `Param`s) in its args and return. A `when` constraint variable bound
//! to the top type (`A :: term()`) is a genuine type variable, so it
//! stays a `Param` rather than flattening to `any()`. `lists:map/2`
//! lowers to `(fun((A) -> B), [A]) -> [B]` with `A`, `B` linking the
//! positions. Callers instantiate these `Param`s at the call site: an
//! uninstantiated `param(N)` is an opaque placeholder, not a wildcard,
//! so `integer()` is not a subtype of a bare `param(N)`. A param that
//! appears in several positions (an element type linking two args) must
//! be unified across them, not satisfied by a single one-position
//! substitution. Constraint-free polymorphic specs like
//! `-spec id(X) -> X.` keep their linkage the same way: the args /
//! return walk binds any free variable as a fresh `Param`.
//!
//! ## Map association precedence
//!
//! Lowering merges a spec's broad (`=>`) map associations into one open
//! rest slot by unioning their key types and value types independently,
//! so the leftmost-association precedence OTP gives when several broad
//! entries compete for that slot is lost: two broad associations that
//! differ only in order lower to the same lattice type. Precedence can
//! also be lost across association categories when a required key
//! overlaps a broad one: the singleton/broad classification ignores the
//! source order, so `#{atom() => integer(), foo := atom()}` and its
//! reverse lower to the same lattice type, while OTP 29.1.2 gives the
//! leftmost association precedence and lowers them to
//! `#{atom()=>integer()}` and `#{'foo':=atom(), atom()=>integer()}`
//! respectively.
//!
//! ## Related crates
//!
//! - `erly-syntax` - the parsed type-expression grammar
//!   ([`erly_syntax::erl_ast::TypeExpr`]) and the per-module [`SpecDb`]
//!   that [`lower_spec_db`] consumes.
//! - `erly-types` (this crate) - the lattice and [`TypeCtx`] this module
//!   produces.
//! - `erly-symbols` - identity types ([`erly_symbols::Atom`],
//!   [`erly_symbols::TypeRef`]) used on the public surface.
//!
//! ## Runtime stance
//!
//! Sans-io and runtime-neutral: a pure transformation from parsed AST to
//! lattice types, with no socket, no threads, no logging. Unknown
//! built-in shapes lower to `any()` rather than panicking, so a newer
//! OTP grammar addition degrades gracefully. Under
//! [`lower_type_expr_in_module`], an unknown *local* named call instead
//! stays nominal (a `user_type` ref), preserving name identity.

mod lower;
mod scope;
mod spec_db;

pub use lower::{lower_type_expr, lower_type_expr_in_module};
pub use scope::TypeParamScope;
pub use spec_db::{LoweredClause, LoweredSpec, LoweredSpecs, LoweredTypeBody, lower_spec_db};

// Re-export the lattice types that appear on this crate's public surface
// so callers naming a `Type` returned here do not need a separate
// `erly-types` dependency just for the name.
pub use crate::{ParamId, Type, TypeCtx};

// The input and identity vocabulary this crate's entry points take and
// hand back: `lower_type_expr` takes a `TypeExpr`, `lower_spec_db` a
// `SpecDb`, `TypeParamScope::bind` an `Atom` and a `ParamId`, and the
// lowered tables are keyed by `FunctionRef` / `TypeRef`.
pub use erly_symbols::{Atom, FunctionRef, ModuleRef, TypeRef};
pub use erly_syntax::erl_ast::TypeExpr;
pub use erly_syntax::spec::SpecDb;
