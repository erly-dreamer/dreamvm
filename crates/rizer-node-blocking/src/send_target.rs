use rizer_symbols::{Atom, NodeName, Pid, Ref};

/// The target of a `Node::send` call.
pub enum SendTarget {
    /// A local pid on this node.
    LocalPid(Pid),
    /// A pid on a remote node.
    RemotePid(Pid),
    /// A registered name on this node.
    LocalName(Atom),
    /// A registered name on a remote node.
    RemoteName {
        /// The remote node.
        node: NodeName,
        /// The registered name.
        name: Atom,
    },
    /// A process alias on a peer (OTP 24+).
    ///
    /// The `alias_ref` was produced by the peer's `erlang:alias/0,1` BIF.
    /// The wire envelope uses `DOP_ALIAS_SEND` (op 33) per `dist.h:140-183`.
    AliasRef {
        /// The peer node that owns the alias.
        peer_node: NodeName,
        /// The alias reference.
        alias_ref: Ref,
    },
}

/// The target of a `Node::link` or `Node::unlink` call.
pub enum LinkTarget {
    /// A local pid on this node.
    LocalPid(Pid),
    /// A pid on a remote node.
    RemotePid(Pid),
}
