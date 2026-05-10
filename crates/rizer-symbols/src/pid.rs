//! Erlang process identifier.

use std::fmt;

use crate::Atom;

/// An Erlang process identifier in the canonical OTP-26
/// `NEW_PID_EXT` shape (tag 88).
///
/// Producer crates widen narrower legacy encodings (`PID_EXT`,
/// tag 103) before constructing a [`Pid`]; this type carries
/// only the canonical form.
///
/// ## Invariants
///
/// - `creation` is `u32`; any value is accepted. OTP emits
///   `creation = 0` for local-encoding fast paths and for
///   non-distributed nodes (see ADR 0012); rejecting it would
///   recast a valid wire-format value as corruption. Consumers
///   that care about the distinction can inspect
///   `pid.creation() == 0`.
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pid {
    /// The originating node's atom.
    node: Atom,
    /// 32-bit big-endian unsigned identifier.
    id: u32,
    /// 32-bit big-endian unsigned serial.
    serial: u32,
    /// 32-bit big-endian unsigned creation. Zero is valid (see
    /// ADR 0012).
    creation: u32,
}

impl Pid {
    /// Construct a [`Pid`] from its canonical OTP-26 fields.
    /// Total: every combination of inputs produces a [`Pid`].
    pub fn new(node: Atom, id: u32, serial: u32, creation: u32) -> Self {
        Self {
            node,
            id,
            serial,
            creation,
        }
    }

    /// The originating node's atom.
    pub fn node(&self) -> &Atom {
        &self.node
    }

    /// The 32-bit process identifier.
    pub fn id(&self) -> u32 {
        self.id
    }

    /// The 32-bit serial number.
    pub fn serial(&self) -> u32 {
        self.serial
    }

    /// The 32-bit creation value. Zero indicates a
    /// local-encoding fast path or non-distributed origin
    /// (see ADR 0012); any non-zero value identifies a
    /// distributed node incarnation.
    pub fn creation(&self) -> u32 {
        self.creation
    }
}

impl fmt::Display for Pid {
    /// Display as `<node.id.serial>` -- a rizer-specific debug-friendly format
    /// showing the node atom, id, and serial. This is **not** byte-equal to OTP
    /// shell output: OTP prints `<creation.id.serial>` for local pids (no node
    /// atom, creation value in the first position). The rizer format is chosen
    /// for human-readability in tool output and log messages where the originating
    /// node name is more useful than the creation counter.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "<{}.{}.{}>", self.node, self.id, self.serial)
    }
}
