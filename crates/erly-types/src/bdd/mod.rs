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

/// Top-level kind partition over [`AtomKind`](crate::kind::AtomKind).
///
/// Two atoms whose value-sets fall in distinct top kinds are trivially
/// disjoint; this partition is what lets `cross_kind_disjoint` (in
/// `apply`) and the positive-top-kind detection (in `ops`) short-circuit
/// before reaching the per-kind leaf rules. The `EmptyList` / `Cons` /
/// `ProperList` atoms collapse into the unified `List` variant.
///
/// One enum, three call sites, three *mappers*: the mapping from
/// `AtomKind` to `TopKind` is not identical across uses, so each call
/// site keeps its own mapper. `cross_kind_disjoint` (apply) and the
/// per-line partition check (leaf) map `ImproperList` to `None` -- its
/// termination value-set can span any kind, so it must defer to the
/// leaf for cross-kind disjointness -- while positive-top-kind detection
/// (ops) folds `ImproperList` into `List`. The shared type is the
/// partition's vocabulary; the per-site mappers are the policy.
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
    Param,
    User,
    Opaque,
}
