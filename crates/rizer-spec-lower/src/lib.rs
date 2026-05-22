//! Lower parsed Erlang type *syntax* into the `rizer-types` *lattice*.
//!
//! `rizer-erl-ast` and `rizer-spec` turn ETF / forms into a typed AST
//! ([`rizer_erl_ast::TypeExpr`], [`rizer_spec::SpecDb`]); this crate is
//! the next step, lowering that shape into [`rizer_types::Type`] values
//! in a caller-supplied [`rizer_types::TypeCtx`]. It is the missing link
//! between "I parsed the type forms" and "I have lattice types I can
//! subtype, intersect, and reason about."
//!
//! The two entry points:
//!
//! - [`lower_type_expr`] walks a single [`TypeExpr`] into a lattice
//!   [`Type`], resolving type variables through a [`TypeParamScope`].
//! - [`lower_spec_db`] lowers a whole module's [`SpecDb`]: it registers
//!   every `-type` / `-opaque` body into the ctx body table (so
//!   `user_type` / `opaque` references resolve), then lowers each `-spec`
//!   / `-callback` to a [`LoweredSpec`].
//!
//! Unknown or forward-compatible shapes lower to [`TypeCtx::any`] rather
//! than panicking, so a newer OTP's absform addition degrades gracefully.
//!
//! The lowering algorithm is borrowed from the sister analyzer's Erlang
//! spec lifter (per CLAUDE.md) but adapted to consume rizer's
//! already-parsed `rizer-erl-ast::TypeExpr` rather than raw ETF terms,
//! and to build `rizer-types` arena types.
//!
//! Layer 4 per ADR 0001 (depends on `rizer-symbols`, `rizer-erl-ast`,
//! `rizer-spec`, `rizer-types`). Sans-io per ADR 0002; no oracle (ADR
//! 0008 N/A -- see `docs/crates/rizer-spec-lower.md`).

#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod lower;
mod scope;
mod spec_db;

pub use lower::lower_type_expr;
pub use scope::TypeParamScope;
pub use spec_db::{LoweredClause, LoweredSpec, LoweredSpecs, LoweredTypeBody, lower_spec_db};

// Re-export the lattice types that appear on this crate's public surface
// so consumers naming a `Type` returned here do not need a separate
// `rizer-types` dependency just for the name.
pub use rizer_types::{Type, TypeCtx};
