//! Lower parsed Erlang type *syntax* into the `erly-types` *lattice*.
//!
//! `erly-erl-ast` and `erly-spec` turn ETF / forms into a typed AST
//! ([`erly_erl_ast::TypeExpr`], [`erly_spec::SpecDb`]); this crate is
//! the next step, lowering that shape into [`erly_types::Type`] values
//! in a caller-supplied [`erly_types::TypeCtx`]. It is the missing link
//! between "I parsed the type forms" and "I have lattice types I can
//! subtype, intersect, and reason about."
//!
//! The two entry points:
//!
//! - [`lower_type_expr`] walks a single [`TypeExpr`](erly_erl_ast::TypeExpr) into a lattice
//!   [`Type`], resolving type variables through a [`TypeParamScope`]. It
//!   has no enclosing-module context, so an unresolved local user-type
//!   reference widens to [`TypeCtx::any`].
//! - [`lower_type_expr_in_module`] is the same single-expr walk but keyed
//!   to an enclosing module: an unresolved local user-type reference stays
//!   *nominal* (a `user_type` ref over its `TypeRef`) rather than widening
//!   to `any()`, so distinct user-types stay distinct. Use this when
//!   comparing types nominally (e.g. signature diffing).
//! - [`lower_spec_db`] lowers a whole module's [`SpecDb`](erly_spec::SpecDb): it registers
//!   every `-type` / `-opaque` body into the ctx body table (so
//!   `user_type` / `opaque` references resolve), then lowers each `-spec`
//!   / `-callback` to a [`LoweredSpec`].
//!
//! Unknown or forward-compatible shapes lower to [`TypeCtx::any`] rather
//! than panicking, so a newer OTP's absform addition degrades gracefully.
//!
//! # Parametric polymorphism in the output
//!
//! A lowered [`LoweredSpec`] can contain free [`erly_types::ParamId`]s in
//! its `args` *and* `ret`: a `when` constraint variable bound to the top
//! type (`A :: term()`) is a genuine type variable, so it stays a `Param`
//! rather than flattening to `any()`. `lists:map/2` lowers to
//! `(fun((A) -> B), [A]) -> [B]` with `A`, `B` linking the positions.
//! **Consumers must instantiate these `Param`s at the call site** -- an
//! uninstantiated `param(N)` is an opaque placeholder, not a wildcard, so
//! `integer()` is *not* a subtype of a bare `param(N)`. A param that
//! appears in several positions (e.g. an element type linking two args)
//! must be *unified* across them, not satisfied by a single one-position
//! substitution. Constraint-free polymorphic specs like
//! `-spec id(X) -> X.` are also handled: the args / return walk binds
//! any free variable into the scope as a fresh `Param`, so the linkage
//! survives just like a `when`-constrained spec.
//!
//! The lowering algorithm is borrowed from the sister analyzer's Erlang
//! spec lifter (per CLAUDE.md) but adapted to consume erly's
//! already-parsed `erly-erl-ast::TypeExpr` rather than raw ETF terms,
//! and to build `erly-types` arena types.
//!
//! Layer 4 per ADR 0001 (depends on `erly-symbols`, `erly-erl-ast`,
//! `erly-spec`, `erly-types`). Sans-io per ADR 0002; no oracle (ADR
//! 0008 N/A -- see `docs/crates/erly-spec-lower.md`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod lower;
mod scope;
mod spec_db;

pub use lower::{lower_type_expr, lower_type_expr_in_module};
pub use scope::TypeParamScope;
pub use spec_db::{LoweredClause, LoweredSpec, LoweredSpecs, LoweredTypeBody, lower_spec_db};

// Re-export the lattice types that appear on this crate's public surface
// so consumers naming a `Type` returned here do not need a separate
// `erly-types` dependency just for the name.
pub use erly_types::{Type, TypeCtx};
