//! Erlang port identifier.

use std::fmt;

use crate::Atom;

/// An Erlang port identifier in the canonical OTP-26
/// `V4_PORT_EXT` shape (tag 120).
///
/// Producer crates widen narrower legacy encodings
/// (`NEW_PORT_EXT`, tag 89) before constructing a [`Port`].
///
/// ## Invariants
///
/// - `creation` is `u32`; any value is accepted. OTP emits
///   `creation = 0` for local-encoding fast paths (see ADR
///   0012); rejecting it would recast a valid wire-format
///   value as corruption.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Port {
    /// The originating node's atom.
    node: Atom,
    /// 64-bit big-endian unsigned identifier.
    id: u64,
    /// 32-bit big-endian unsigned creation. Zero is valid (see
    /// ADR 0012).
    creation: u32,
}

impl Port {
    /// Construct a [`Port`] from its canonical OTP-26 fields.
    /// Total: every combination of inputs produces a [`Port`].
    pub fn new(node: Atom, id: u64, creation: u32) -> Self {
        Self { node, id, creation }
    }

    /// The originating node's atom.
    pub fn node(&self) -> &Atom {
        &self.node
    }

    /// The 64-bit port identifier.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The 32-bit creation value. Zero indicates a
    /// local-encoding fast path (see ADR 0012); any non-zero
    /// value identifies a distributed node incarnation.
    pub fn creation(&self) -> u32 {
        self.creation
    }
}

impl fmt::Display for Port {
    /// Display as `#Port<node.id>` -- a rizer-specific debug-friendly format
    /// showing the node atom and id. This is **not** byte-equal to OTP shell
    /// output: OTP prints `#Port<creation.id>` with the numeric creation value
    /// in the first position. The rizer format is chosen for human-readability
    /// in tool output and log messages where the originating node name is more
    /// useful than the creation counter.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#Port<{}.{}>", self.node, self.id)
    }
}
