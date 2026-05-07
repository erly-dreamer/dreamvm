//! Erlang port identifier.

use crate::Atom;

/// An Erlang port identifier in the canonical OTP-26
/// `V4_PORT_EXT` shape (tag 120).
///
/// Producer crates widen narrower legacy encodings
/// (`NEW_PORT_EXT`, tag 89) before constructing a [`Port`].
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Port {
    /// The originating node's atom.
    pub node: Atom,
    /// 64-bit big-endian unsigned identifier.
    pub id: u64,
    /// 32-bit big-endian unsigned creation. Zero is reserved.
    pub creation: u32,
}
