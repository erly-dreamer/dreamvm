//! Erlang process identifier.

use crate::Atom;

/// An Erlang process identifier in the canonical OTP-26
/// `NEW_PID_EXT` shape (tag 88).
///
/// Producer crates widen narrower legacy encodings (`PID_EXT`,
/// tag 103) before constructing a [`Pid`]; this type carries
/// only the canonical form.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Pid {
    /// The originating node's atom.
    pub node: Atom,
    /// 32-bit big-endian unsigned identifier.
    pub id: u32,
    /// 32-bit big-endian unsigned serial.
    pub serial: u32,
    /// 32-bit big-endian unsigned creation. Zero is reserved.
    pub creation: u32,
}
