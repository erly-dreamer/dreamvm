//! Set-theoretic type lattice for the BEAM languages.
//!
//! Types are sets of values; the operators are union ([`ops::sup`]),
//! intersection ([`ops::inf`]), and negation ([`ops::negate`]).
//! Subtyping is set inclusion, decided by emptiness checking on
//! `A & ~B`. The model follows Castagna et al.'s set-theoretic types as
//! adapted in Castagna / Duboc / Valim 2023 ("Design Principles of the
//! Elixir Type System"). The lattice algebra is borrowed from a sister
//! BEAM analyzer and re-architected to be salsa-free per ADR 0027.
//!
//! # Arena BDD manager (ADR 0027)
//!
//! Every type is encoded as a binary decision diagram (BDD) over
//! [`AtomKind`](kind::AtomKind) decisions. A [`Type`](ctx::Type) is a
//! `Copy` newtype over a `u32` index into a [`TypeCtx`](ctx::TypeCtx)
//! arena; equality is index comparison and structural sharing is the
//! unique-table's job. The ctx owns the unique-table (hash-cons), the
//! computed-table (memoised apply results), the user-type / opaque body
//! table, and the bounded expand-limit state -- all behind interior
//! mutability so the ctx threads through the recursive algebra as
//! `&TypeCtx`, never `&mut`. There is no `'db` lifetime and no salsa.
//!
//! # Layering
//!
//! Layer 2 per ADR 0001; depends only on `rizer-symbols` for identity
//! types (`Atom` / `Mfa` / `TypeRef`; ADR 0004). Sans-io, salsa-free,
//! no logging (ADR 0002 / 0003).
//!
//! A [`Type`](ctx::Type) index is only meaningful against the
//! [`TypeCtx`](ctx::TypeCtx) that minted it. Mixing indices from two
//! contexts is a construction bug; debug builds assert against it.

#![forbid(unsafe_code)]
// The crate is built in staged chunks (ADR 0027 re-architecting). The
// emptiness walk (`bdd::leaf`), substitution (`bdd::substitute`), and the
// pretty-printer are stubbed `todo!`s until their chunk lands, so their
// ctx / body-table / widening collaborators read as dead until wired.
// This allow is removed once the algebra is fully in place.
#![allow(dead_code)]

mod bdd;
pub mod ctx;
pub mod kind;
pub mod ops;
pub mod pretty;
pub mod widening;

pub use ctx::{Type, TypeCtx};
pub use kind::{AtomKind, FloatLit, IntBound, IntRange, MapShape, ParamId, TypeKind};
pub use ops::{
    arithmetic_promotion, inf, is_empty, is_empty_in, is_subtype, is_subtype_in, negate, sup,
    unary_arithmetic_promotion,
};
pub use widening::{WideningParams, WideningPreset};
