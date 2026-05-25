use rizer_symbols::{Atom, NodeName, Pid};

/// The destination of a `Node::send` call.
pub enum SendTarget {
    /// A local pid (this node).
    LocalPid(Pid),
    /// A registered name on this node.
    LocalName(Atom),
    /// A remote pid (on a connected peer).
    RemotePid(Pid),
    /// A registered name on a specific peer node.
    RemoteName {
        /// The peer node.
        node: NodeName,
        /// The registered name.
        name: Atom,
    },
}
