//! Erlang port identifier.

use std::fmt;

use crate::Atom;
use crate::ConstructionError;

/// An Erlang port identifier in the canonical OTP-26
/// `V4_PORT_EXT` shape (tag 120).
///
/// Producer crates widen narrower legacy encodings
/// (`NEW_PORT_EXT`, tag 89) before constructing a [`Port`].
///
/// ## Invariants
///
/// - `creation` is never zero. Zero is reserved by OTP; the
///   [`Port::new`] constructor rejects it with
///   [`ConstructionError::ReservedCreation`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Port {
    /// The originating node's atom.
    node: Atom,
    /// 64-bit big-endian unsigned identifier.
    id: u64,
    /// 32-bit big-endian unsigned creation. Never zero.
    creation: u32,
}

impl Port {
    /// Construct a [`Port`] from its canonical OTP-26 fields.
    ///
    /// # Errors
    ///
    /// Returns [`ConstructionError::ReservedCreation`] if `creation == 0`.
    pub fn new(node: Atom, id: u64, creation: u32) -> Result<Self, ConstructionError> {
        if creation == 0 {
            return Err(ConstructionError::ReservedCreation);
        }
        Ok(Self { node, id, creation })
    }

    /// The originating node's atom.
    pub fn node(&self) -> &Atom {
        &self.node
    }

    /// The 64-bit port identifier.
    pub fn id(&self) -> u64 {
        self.id
    }

    /// The 32-bit creation value. Always non-zero.
    pub fn creation(&self) -> u32 {
        self.creation
    }
}

impl fmt::Display for Port {
    /// Display as `#Port<node.id>` -- analogous to the Erlang shell format.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "#Port<{}.{}>", self.node, self.id)
    }
}
