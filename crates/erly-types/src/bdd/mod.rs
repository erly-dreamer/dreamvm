//! Binary Decision Diagram encoding for the type lattice.
//!
//! Each [`Type`](crate::ctx::Type) indexes one [`BddNode`](node::BddNode)
//! in the ctx arena; identical nodes share an index via the unique-table.
//! Hash-consing, cheap equality, recursive-type back-edges, and shared
//! sub-graphs all fall out of the encoding.
//!
//! Modules:
//!
//! - `node`: the `BddNode` enum.
//! - `order`: total order on `AtomKind` for Bryant canonical form.
//! - `apply`: `bdd_or`, `bdd_and`, `bdd_not`, `mk_branch` with reduction
//!   and per-kind merging.
//! - `leaf`: per-kind emptiness rules; the Frisch tally rule lives here.
//! - `view`: reconstruct a `TypeKind` for pattern-matching consumers.
//! - `body`: the body table for resolving `UserType` / `Opaque`.
//! - `substitute`: `Param` substitution and D-OPAQUE-VIEW opaque
//!   expansion.

pub(crate) mod apply;
pub(crate) mod body;
pub(crate) mod leaf;
pub(crate) mod node;
pub(crate) mod order;
pub(crate) mod substitute;
pub(crate) mod view;
