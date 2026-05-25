//! [`GlobalHost`]: the async local global name registry.

use std::collections::HashMap;

use rizer_etf::Term;
use rizer_node_tokio::{Node, SendTarget};
use rizer_symbols::{Atom, Pid};

use crate::error::GlobalHostError;

/// A local `global` name registry hosted by a tokio [`Node`].
///
/// `GlobalHost` maintains a local name-to-pid registry in the style of OTP's
/// `global` module. It supports `register_name`, `unregister_name`,
/// `whereis_name`, and `send` on the local node.
///
/// # Local-only limitation
///
/// The full OTP `global` protocol maintains a cluster-wide registry via a
/// distributed lock-set protocol. This implementation is local-node only:
/// `whereis_name` only returns locally-registered pids; `send` only delivers
/// to locally-registered pids. Remote registrations are not visible.
///
/// See `docs/crates/rizer-global-host-tokio.md` Out-of-scope for the
/// deferred trigger.
///
/// # OTP reference
///
/// - `global:register_name/2`: `global.erl:205-224`
/// - `global:unregister_name/1`: `global.erl:241-261`
/// - `global:whereis_name/1`: `global.erl:267-270`
/// - `global:send/2`: `global.erl:277-300`
///
/// Layer 8 per `crates/xtask/src/main.rs::layer_map`.
pub struct GlobalHost {
    /// The local name registry: name atom -> pid.
    registry: HashMap<Atom, Pid>,
}

impl GlobalHost {
    /// Create a new `GlobalHost`.
    ///
    /// No node interaction occurs at construction time; the registry starts
    /// empty.
    pub fn new() -> Self {
        GlobalHost {
            registry: HashMap::new(),
        }
    }

    /// Register `name` -> `pid` in the local registry.
    ///
    /// Returns `Err(AlreadyRegistered)` if the name is already taken.
    ///
    /// Reference: `global.erl:205-224`.
    pub fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), GlobalHostError> {
        if self.registry.contains_key(&name) {
            return Err(GlobalHostError::AlreadyRegistered { name });
        }
        self.registry.insert(name, pid);
        Ok(())
    }

    /// Remove the registration for `name`.
    ///
    /// Returns `Err(NotRegistered)` if the name is not in the local registry.
    ///
    /// Reference: `global.erl:241-261`.
    pub fn unregister_name(&mut self, name: &Atom) -> Result<(), GlobalHostError> {
        if self.registry.remove(name).is_none() {
            return Err(GlobalHostError::NotRegistered { name: name.clone() });
        }
        Ok(())
    }

    /// Look up the pid registered under `name`.
    ///
    /// Returns `None` if the name is not registered locally.
    ///
    /// Reference: `global.erl:267-270`.
    pub fn whereis_name(&self, name: &Atom) -> Option<&Pid> {
        self.registry.get(name)
    }

    /// Send `message` to the pid registered under `name`.
    ///
    /// Returns `Err(NotRegistered)` if `name` is not in the local registry.
    ///
    /// Reference: `global.erl:277-300`.
    pub async fn send(
        &self,
        node: &Node,
        name: &Atom,
        message: Term,
    ) -> Result<(), GlobalHostError> {
        let pid = self
            .registry
            .get(name)
            .ok_or_else(|| GlobalHostError::NotRegistered { name: name.clone() })?;

        let target = if pid.node().as_str() == node.name().as_str() {
            SendTarget::LocalPid(pid.clone())
        } else {
            SendTarget::RemotePid(pid.clone())
        };
        node.send(target, message).await?;
        Ok(())
    }

    /// Return the number of locally-registered names.
    pub fn registered_count(&self) -> usize {
        self.registry.len()
    }

    /// Return all locally-registered names.
    pub fn registered_names(&self) -> Vec<Atom> {
        self.registry.keys().cloned().collect()
    }
}

impl Default for GlobalHost {
    fn default() -> Self {
        Self::new()
    }
}
