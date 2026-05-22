//! The BDD node type.
//!
//! A `BddNode` is one of three things:
//!
//! - `True`: the constant universe (`any()`).
//! - `False`: the constant empty set (`none()`).
//! - `Branch { atom, if_in, if_out }`: a decision on whether a value
//!   satisfies `atom`. `if_in` is the BDD restricted to values that
//!   satisfy `atom`; `if_out` is the BDD restricted to values that do
//!   not. Both children are [`Type`] indices, so the recursion lives in
//!   the ctx arena and not in the node itself.
//!
//! The node is `Hash + Eq` so it can key the ctx's unique-table.

use crate::ctx::Type;
use crate::kind::AtomKind;

/// A node in the binary decision diagram. See module docs.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum BddNode {
    /// The constant universe.
    True,
    /// The constant empty set.
    False,
    /// A decision on whether a value satisfies `atom`.
    Branch {
        atom: AtomKind,
        if_in: Type,
        if_out: Type,
    },
}

impl BddNode {
    /// `true` if this node is the constant universe.
    pub fn is_true(&self) -> bool {
        matches!(self, BddNode::True)
    }

    /// `true` if this node is the constant empty set.
    pub fn is_false(&self) -> bool {
        matches!(self, BddNode::False)
    }
}
