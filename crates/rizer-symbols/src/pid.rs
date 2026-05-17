//! Erlang process identifier.

use std::fmt;

use crate::Atom;

/// An Erlang process identifier in the canonical `NEW_PID_EXT`
/// shape (tag 88).
///
/// `NEW_PID_EXT` with `DFLAG_BIG_CREATION` became the universal
/// canonical form in OTP 23, when `DFLAG_BIG_CREATION` was made
/// mandatory in the distribution handshake.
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

    /// Parse a [`Pid`] from the textual form found in `erl_crash.dump` files:
    /// `<NodeIndex.Id.Serial>`, e.g. `<0.42.0>`.
    ///
    /// The crash-dump text shape has no node atom and no creation field; this
    /// constructor supplies the rizer-crashdump convention:
    /// - The `NodeIndex` slot (first component) is discarded: for local
    ///   non-distributed runs it is always `0`; for distributed nodes the
    ///   dump's node table maps index -> atom, which the caller resolves before
    ///   calling this function.
    /// - `node` is supplied by the caller (typically the `=node:Name` atom or
    ///   `nonode@nohost` for non-distributed nodes).
    /// - `creation = 1` (not 0): the dump records post-restart pids; using 1
    ///   keeps crashdump-origin pids distinguishable from live local-encoding
    ///   pids (which carry `creation = 0` on OTP's
    ///   `DFLAG_LOCAL_EXT`/`DFLAG_ETS_COMPRESSED` fast path). ADR 0012
    ///   permits any creation value.
    ///
    /// Returns `None` if `text` does not match the expected shape
    /// (`<digits.digits.digits>`, no whitespace, no extra content).
    pub fn from_crashdump_text(text: &str, local_node: Atom) -> Option<Self> {
        // Must start with '<' and end with '>'.
        let inner = text.strip_prefix('<')?.strip_suffix('>')?;
        // Split on '.', expect exactly three components.
        let mut parts = inner.splitn(4, '.');
        let _node_index: u32 = parts.next()?.parse().ok()?;
        let id: u32 = parts.next()?.parse().ok()?;
        let serial: u32 = parts.next()?.parse().ok()?;
        // Ensure there is no fourth component (no extra dots).
        if parts.next().is_some() {
            return None;
        }
        Some(Self::new(local_node, id, serial, 1))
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
