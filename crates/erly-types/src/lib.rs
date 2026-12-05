//! Build and reason about BEAM types as a set-theoretic lattice.
//!
//! Types are sets of values; the operators are union ([`ops::sup`]),
//! intersection ([`ops::inf`]), and negation ([`ops::negate`]).
//! Subtyping is set inclusion, decided by emptiness checking on
//! `A & ~B`. The model follows Castagna et al.'s set-theoretic types as
//! adapted in "Design Principles of the Elixir Type System" (Castagna,
//! Duboc, Valim 2023).
//!
//! ## Quick start
//!
//! ```
//! use erly_symbols::Atom;
//! use erly_types::{IntRange, IntBound, TypeCtx, ops};
//!
//! let ctx = TypeCtx::new();
//!
//! // Build types: atom literals, integer ranges, unions.
//! let ok = ctx.atom_lit(Atom::known("ok"));
//! let err = ctx.atom_lit(Atom::known("error"));
//! let results = ctx.union(vec![ok, err]);
//! let one_to_ten = ctx.int_range(IntRange {
//!     low: IntBound::Value(1),
//!     high: IntBound::Value(10),
//! });
//!
//! // Subtyping, intersection, and emptiness are set operations.
//! assert!(ops::is_subtype(&ctx, one_to_ten, ctx.integer()));
//! assert!(ops::is_empty(&ctx, ops::inf(&ctx, one_to_ten, ctx.atom_any())));
//! assert!(ops::is_subtype(&ctx, ok, results));
//! ```
//!
//! ## Background
//!
//! Erlang typespecs describe types with a fixed vocabulary: `integer()`,
//! `atom()`, `[T]`, `{A, B}`, `fun((A) -> B)`, and so on (Elixir specs
//! lower to the same Erlang forms; Gleam's surface annotations differ).
//! A type checker or analyser needs to decide
//! relationships between these: is `1..10` a subtype of `integer()`? Is
//! `ok` disjoint from `1..10`? Set-theoretic types answer these questions
//! by treating every type as the set of values it admits, and reducing
//! subtype and disjointness queries to emptiness checks on
//! intersections and complements.
//!
//! Every type is encoded as a binary decision diagram (BDD) over
//! [`AtomKind`] decisions. A [`Type`] is a `Copy` newtype over a `u32`
//! index into a [`TypeCtx`] arena; equality is index comparison and
//! structural sharing is the unique-table's job. The ctx owns the
//! unique-table (hash-cons), the computed-table (memoised operation
//! results), the user-type / opaque body table, and the bounded
//! expand-limit state, all behind interior mutability so the recursive
//! algebra threads through as `&TypeCtx`, never `&mut`.
//!
//! ## Main entry points
//!
//! - [`TypeCtx`] - the arena. Construct one, then build types and run
//!   lattice operations against it.
//! - [`Type`] - a hash-consed handle into a `TypeCtx`. `Copy`, cheap to
//!   compare, only meaningful against the ctx that minted it.
//! - [`ops`] - free functions for [`sup`], [`inf`], [`negate`],
//!   [`is_subtype`], and [`is_empty`]. `TypeCtx` has method wrappers
//!   (`union`, `intersection`, `negation`) for convenience.
//! - [`AtomKind`] / [`TypeKind`] - the data shapes stored in the BDD and
//!   the structural view reconstructed on demand for pattern-matching
//!   callers. Named user types and opaques expose their immutable arguments
//!   through [`NamedTypeArgs`], which dereferences to `[Type]`.
//! - [`pretty::render`] - render a type back to Erlang typespec syntax,
//!   with documented diagnostic spellings for shapes Erlang source
//!   cannot express (`cons(H, T)`, `improper_list_tail(H, T)`, `not T`,
//!   one-sided ranges); see the module docs.
//! - [`WideningParams`] / [`WideningPreset`] - configure how eagerly the
//!   lattice collapses large unions and bounds recursive unfolding.
//!
//! ## Related crates
//!
//! - `erly-symbols` - identity types (`Atom`, `TypeRef`, `ModuleRef`)
//!   used as leaf values and named-type references.
//! - `erly-types-stdlib` - registers the Erlang/STDLib built-in type
//!   bodies into a `TypeCtx` so user code can reference `queue:queue()`,
//!   `sets:set/1`, and friends.
//! - `erly-syntax` - parses `-spec` and `-type` declarations lowered into
//!   this lattice under `feature = "spec-lower"`.
//!
//! ## Runtime stance and limitations
//!
//! Pure data. No I/O, no async, no logging. [`Type`] handles are `Send +
//! Sync` plain indices; [`TypeCtx`] uses interior mutability (`RefCell` /
//! `Cell`) over `Rc`-shared snapshot storage, so it is neither `Send`
//! nor `Sync`: keep it on one thread and pass it by shared reference.
//!
//! A [`Type`] index is only meaningful against the [`TypeCtx`] that
//! minted it. Mixing indices from two contexts is a construction bug;
//! out-of-bounds index access panics on arena lookup. The ctx does not
//! tag indices with a ctx id.
//!
//! Function-arrow emptiness uses an exponential subset rule capped at 24
//! live positive arrows. Above that bound it conservatively reports the
//! candidate line non-empty. At or below the bound, the subset walk uses
//! `O(positive arrows * arity + negative arrows)` traversal state; this
//! excludes types interned in the ctx arena and its operation caches.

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
