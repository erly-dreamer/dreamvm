//! Check which values an Erlang or Elixir type specification admits. In Rust,
//! you build types in a [`TypeCtx`] and compare them as sets of BEAM values.
//! For example, you can ask whether a function that promises `ok | error`
//! can satisfy a caller expecting an atom (a named constant).
//!
//! # Quick start
//!
//! ```toml
//! [dependencies]
//! erly-types = "0.1"
//! ```
//!
//! ```rust
//! use erly_types::{Atom, TypeCtx, ops};
//!
//! let ctx = TypeCtx::new();
//! let ok = ctx.atom_lit(Atom::known("ok"));
//! let error = ctx.atom_lit(Atom::known("error"));
//! let result = ctx.union(vec![ok, error]);
//!
//! assert!(ops::is_subtype(&ctx, result, ctx.atom_any()));
//! assert!(!ops::is_subtype(&ctx, ctx.atom_any(), result));
//! ```
//!
//! Both possible results are atoms, so the caller can accept either one.
//! Reversing the check fails because `atom()` also admits names other than
//! `ok` and `error`.
//!
//! # Working with types
//!
//! - [`Type`] is a small handle into a [`TypeCtx`]. Build and compare types in
//!   the same context. Independently created contexts can assign the same
//!   handle to different types.
//! - Use [`ops::inf`] to intersect two types and [`ops::is_empty`] to check
//!   whether they have any values in common. Use [`render`] to show a type in
//!   a diagnostic.
//! - [`WideningParams`] controls how much work to spend expanding complex
//!   types. A subtype check can return false when it reaches the expansion
//!   limit. Function-type emptiness checks are also conservative above 24
//!   live positive function arrows.
//!
//! # Feature flags
//!
//! The default build includes type construction, comparison, and rendering.
//! `spec-lower` converts parsed Erlang type and function declarations into
//! types in your context. `serde` enables Serde support on shared symbol types
//! and on term and syntax dependencies when they're enabled.

#![forbid(unsafe_code)]
#![allow(clippy::missing_errors_doc, clippy::missing_panics_doc)]

mod bdd;
pub mod ctx;
pub mod kind;
pub mod ops;
pub mod pretty;
#[cfg(feature = "spec-lower")]
pub mod spec_lower;
pub mod widening;

// The identity types this crate's own surface takes and hands back:
// `TypeCtx::atom_lit` takes an `Atom`, `define_body` a `TypeRef`, and
// `substitute_in_module_opaques` a `ModuleRef`.
pub use erly_symbols::{Atom, ModuleRef, TypeRef};

pub use bdd::substitute::{
    substitute_in_module_opaques, substitute_params, substitute_params_at_indices,
};
pub use ctx::{Type, TypeCtx};
pub use kind::{
    AtomKind, FloatLit, ImproperListAtom, IntBound, IntRange, MapShape, NamedTypeArgs, ParamId,
    TypeKind,
};
pub use ops::{
    arithmetic_promotion, inf, is_empty, is_empty_in, is_subtype, is_subtype_in, negate, sup,
    unary_arithmetic_promotion,
};
pub use pretty::render;
pub use widening::{WideningParams, WideningPreset};
