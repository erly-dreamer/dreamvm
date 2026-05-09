//! Erlang process identifier.

use std::fmt;

use crate::Atom;
use crate::ConstructionError;

/// An Erlang process identifier in the canonical OTP-26
/// `NEW_PID_EXT` shape (tag 88).
///
/// Producer crates widen narrower legacy encodings (`PID_EXT`,
/// tag 103) before constructing a [`Pid`]; this type carries
/// only the canonical form.
///
/// ## Invariants
///
/// - `creation` is never zero. Zero is reserved by OTP; the
///   [`Pid::new`] constructor rejects it with
///   [`ConstructionError::ReservedCreation`].
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Pid {
    /// The originating node's atom.
    node: Atom,
    /// 32-bit big-endian unsigned identifier.
    id: u32,
    /// 32-bit big-endian unsigned serial.
    serial: u32,
    /// 32-bit big-endian unsigned creation. Never zero.
    creation: u32,
}

impl Pid {
    /// Construct a [`Pid`] from its canonical OTP-26 fields.
    ///
    /// # Errors
    ///
    /// Returns [`ConstructionError::ReservedCreation`] if `creation == 0`.
    pub fn new(node: Atom, id: u32, serial: u32, creation: u32) -> Result<Self, ConstructionError> {
        if creation == 0 {
            return Err(ConstructionError::ReservedCreation);
        }
        Ok(Self {
            node,
            id,
            serial,
            creation,
        })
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

    /// The 32-bit creation value. Always non-zero.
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
