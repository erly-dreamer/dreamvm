use rizer_symbols::{Atom, NodeName, Pid, Ref};

use crate::config::NodeConfig;
use crate::error::NodeError;
use crate::identity::ProcessRegistry;
use crate::names::NamedProcessRegistry;

/// A Rust-side BEAM distribution node.
///
/// Owns the process registry, named-process registry, mailboxes, and the
/// dist acceptor loop.
pub struct Node {
    name: NodeName,
    creation: u32,
    process_registry: ProcessRegistry,
    named_processes: NamedProcessRegistry,
}

impl Node {
    #[doc(hidden)]
    pub fn for_test(config: NodeConfig) -> Result<Self, NodeError> {
        config.validate()?;
        let node_atom = rizer_symbols::Atom::from_utf8(config.name.as_str().as_bytes())
            .expect("NodeName::parse already validated UTF-8");
        let process_registry = ProcessRegistry::new(node_atom, config.creation);
        Ok(Self {
            name: config.name,
            creation: config.creation,
            process_registry,
            named_processes: NamedProcessRegistry::new(),
        })
    }

    /// The fully-qualified node name.
    pub fn name(&self) -> &NodeName {
        &self.name
    }

    /// The creation counter for this node instance.
    pub fn creation(&self) -> u32 {
        self.creation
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
}
