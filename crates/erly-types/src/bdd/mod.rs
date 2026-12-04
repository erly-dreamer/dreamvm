//! Binary Decision Diagram encoding for the type lattice.
//!
//! Each [`Type`](crate::ctx::Type) indexes one [`BddNode`](node::BddNode)
//! in the ctx arena; identical nodes share an index via the unique-table.
//! Hash-consing, cheap equality, and shared sub-graphs fall out of the
//! encoding; named-type recursion is not an arena edge: `UserType` /
//! `Opaque` bodies resolve through the body table (`body`) at
//! emptiness time.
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
//! - `substitute`: `Param` substitution and in-module opaque expansion.

pub(crate) mod apply;
pub(crate) mod body;
pub(crate) mod leaf;
pub(crate) mod node;
pub(crate) mod order;
pub(crate) mod substitute;
pub(crate) mod view;

/// Top-level kind partition over [`AtomKind`](crate::kind::AtomKind).
///
/// Two atoms whose value-sets fall in distinct top kinds are trivially
/// disjoint; this partition is what lets `cross_kind_disjoint` (in
/// `apply`) and the positive-top-kind detection (in `ops`) short-circuit
/// before reaching the per-kind leaf rules. The `EmptyList` / `Cons` /
/// `ProperList` atoms collapse into the unified `List` variant.
///
/// A parameter's kind is unknown until substitution. An improper list
/// can also span kinds when its termination type admits non-list values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum TopKind {
    Atom,
    Int,
    Float,
    Bitstring,
    Tuple,
    /// Unified list kind: `EmptyList`, `Cons`, `ProperList`.
    List,
    Map,
    Function,
    Pid,
    Port,
    Reference,
    User,
    Opaque,
}
