use std::net::SocketAddr;

use rizer_symbols::{Atom, NodeName, Pid, Ref};

use crate::error::NodeError;
use crate::identity::ProcessRegistry;
use crate::names::NamedProcessRegistry;
use crate::spawn::NodeReplyHandle;

/// A Rust-side BEAM distribution node.
///
/// Owns the process registry, named-process registry, mailboxes, and the
/// dist acceptor loop. Chunk 1 exposes identity allocation and named-process
/// operations; the full lifecycle (`start`, `poll`, `send`, link / monitor /
/// exit, outbound peer management) lands in chunks 2-4.
pub struct Node {
    name: NodeName,
    creation: u32,
    process_registry: ProcessRegistry,
    named_processes: NamedProcessRegistry,
}

impl Node {
    /// The fully-qualified node name.
    pub fn name(&self) -> &NodeName {
        &self.name
    }

    /// The creation counter for this node instance.
    pub fn creation(&self) -> u32 {
        self.creation
    }

    /// The address the dist TCP listener is bound to.
    ///
    /// Returns `0.0.0.0:0` in chunk 1; the real bound address is available
    /// after `Node::start` lands in chunk 2.
    pub fn listen_addr(&self) -> SocketAddr {
        "0.0.0.0:0".parse().expect("0.0.0.0:0 is a valid address")
    }

    /// Allocate a fresh local pid from this node's process registry.
    pub fn local_pid(&mut self) -> Pid {
        self.process_registry.allocate_pid()
    }

    /// Allocate a fresh local reference from this node's process registry.
    pub fn local_ref(&mut self) -> Ref {
        self.process_registry.allocate_ref()
    }

    /// Register a name -> pid mapping.
    ///
    /// Fails with `NodeError::NameAlreadyRegistered` if the name is taken.
    pub fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), NodeError> {
        self.named_processes.register_name(name, pid)
    }

    /// Remove a name -> pid mapping.
    ///
    /// Fails with `NodeError::NameNotRegistered` if the name is absent.
    pub fn unregister_name(&mut self, name: Atom) -> Result<(), NodeError> {
        self.named_processes.unregister_name(name)
    }

    /// Look up the pid registered under `name`.
    pub fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.named_processes.whereis(name)
    }

    /// All currently-registered names, sorted alphabetically.
    pub fn registered_names(&self) -> Vec<Atom> {
        self.named_processes.registered_names()
    }

    /// All connected peer node names.
    ///
    /// Returns an empty vec in chunk 1; peer management lands in chunk 2.
    pub fn peers(&self) -> Vec<NodeName> {
        Vec::new()
    }

    /// A clonable `Send + Sync` side-handle for enqueuing deferred
    /// SPAWN_REQUEST replies. See ADR 0023.
    pub fn reply_handle(&self) -> NodeReplyHandle {
        NodeReplyHandle { _private: () }
    }

    /// Shut down the node, releasing all resources.
    pub fn shutdown(self) -> Result<(), NodeError> {
        Ok(())
    }
}
