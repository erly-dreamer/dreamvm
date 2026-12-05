//! Identity types for the Erlang distribution handshake.

use erly_symbols::NodeName;

use crate::DFlags;

/// The role of a node in a distribution handshake.
///
/// The initiator sends the first `send_name` message; the acceptor waits
/// for it. The wire-format rules for each step differ slightly between
/// the two roles, mirroring the OTP `dist_util.erl` state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HandshakeRole {
    /// This node opens the connection and sends `send_name` first.
    Initiator,
    /// This node listens for an incoming `send_name` before responding.
    Acceptor,
}

/// The local node's identity as announced in the distribution handshake.
///
/// `creation` is normally an EPMD-assigned non-zero value, but this
/// type does not enforce non-zero. Creation=0 is a valid wire-format
/// value (OTP emits it for local-encoding fast paths); the dist codec
/// trusts the caller to pass a sensible value for distribution context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HandshakeIdentity {
    /// The full node name (`name@host` format).
    pub node_name: NodeName,
    /// The creation counter, assigned by EPMD at registration time.
    pub creation: u32,
    /// Whether this node is the initiator or acceptor in the handshake.
    pub role: HandshakeRole,
    /// The capability flags this node announces to the peer.
    pub dflags: DFlags,
}

impl HandshakeIdentity {
    /// Construct a `HandshakeIdentity`. Total: every combination
    /// of inputs produces a value.
    pub fn new(node_name: NodeName, creation: u32, role: HandshakeRole, dflags: DFlags) -> Self {
        Self {
            node_name,
            creation,
            role,
            dflags,
        }
    }

    /// Returns the creation counter.
    pub fn creation(&self) -> u32 {
        self.creation
    }

    /// Replace the creation counter.
    ///
    /// A node's creation is normally assigned by EPMD at registration time and
    /// is not known when the `HandshakeIdentity` is first constructed (the
    /// caller passes a placeholder). After registering, the adapter adopts the
    /// EPMD-assigned value via this setter so that accepted handshakes advertise
    /// the current incarnation's creation. This mirrors OTP's
    /// `net_kernel:set_node(Node, Creation)` ->  `erlang:setnode(Node, Creation)`,
    /// which sets the node's creation to the value `erl_epmd:register_node/3`
    /// returned.
    pub fn set_creation(&mut self, creation: u32) {
        self.creation = creation;
    }

    /// Replace this identity's node name and creation with the values an
    /// acceptor assigned during a `DFLAG_NAME_ME` (`'named:'`) dynamic-name
    /// handshake.
    ///
    /// A node that initiates with `DFLAG_NAME_ME` sends only its host and lets
    /// the acceptor pick its full node name and creation. The `'named:'`
    /// status only proposes that identity: the initiator adopts it once the
    /// caller accepts the proposal through
    /// [`Handshake::resolve_dynamic_name`](crate::Handshake::resolve_dynamic_name)
    /// (OTP's `dist_util.erl` `recv_status` sets `this_node` /
    /// `this_creation` from the `snamed:` reply). Crate-internal: only the
    /// handshake state machine calls this, after validating the assigned
    /// name's host and receiving that acceptance.
    pub(crate) fn assign_dynamic(&mut self, node_name: NodeName, creation: u32) {
        self.node_name = node_name;
        self.creation = creation;
    }
}

/// The remote peer's node name and creation, as used during and after
/// handshake negotiation.
///
/// Distinct from [`HandshakeIdentity`], which describes the local node. For
/// an ordinary peer both values are read from the wire: `name`
/// is parsed via [`NodeName::parse`] (validated as a syntactically correct
/// node name); `creation` is read verbatim (creation=0 is accepted; OTP emits
/// it for local-encoding fast paths). For a dynamic-name (`DFLAG_NAME_ME`)
/// peer, the acceptor's caller assigns both values through
/// [`Handshake::assign_dynamic_peer`](crate::Handshake::assign_dynamic_peer).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PeerInfo {
    /// The full node name of the remote peer.
    pub name: NodeName,
    /// The creation counter of the remote peer, as read from the wire or
    /// assigned for a dynamic-name peer. Creation=0 is accepted (OTP emits
    /// it for local-encoding fast paths), so this field carries the value
    /// verbatim without a non-zero guard.
    pub creation: u32,
}
