//! [`GlobalHost`]: the local global name registry.

use std::collections::HashMap;

use erly_etf::Term;
use erly_node_blocking::{Node, NodeEvent, SendTarget};
use erly_symbols::{Atom, Pid};

use crate::error::GlobalHostError;

/// A local `global` name registry hosted by a blocking [`Node`].
///
/// `GlobalHost` maintains a local name-to-pid registry in the style of OTP's
/// `global` module. It supports `register_name`, `unregister_name`,
/// `whereis_name`, and `send` on the local node.
///
/// # Local-only limitation
///
/// The full OTP `global` protocol maintains a cluster-wide registry via a
/// distributed lock-set protocol. This crate is local-node only:
/// `whereis_name` only returns locally-registered pids; `send` only delivers
/// to locally-registered pids. Remote registrations are not visible.
///
/// See `docs/crates/erly-global-host-blocking.md` Out-of-scope for the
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
    pub fn with_node(_node: &mut Node) -> Result<Self, GlobalHostError> {
        Ok(GlobalHost {
            registry: HashMap::new(),
        })
    }

    /// Register `name` -> `pid` in the local registry.
    ///
    /// Returns `Err(AlreadyRegistered)` if the name is already taken by
    /// another pid.
    ///
    /// Returns `Err(PidAlreadyRegistered)` if `pid` is already registered
    /// under a different name. OTP `global:register_name/2` runs a
    /// `check_dupname` before accepting a new registration
    /// (`global.erl:452-482`). The `allow` escape hatch (kernel-wide
    /// `global_multi_name_action` config) is NOT modelled here.
    ///
    /// OTP `global:register_name/2` performs a cluster-wide transaction; this
    /// implementation is local-only.
    ///
    /// Reference: `global.erl:205-224`, `global.erl:452-482`.
    pub fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), GlobalHostError> {
        if self.registry.contains_key(&name) {
            return Err(GlobalHostError::AlreadyRegistered { name });
        }
        if let Some((existing_name, _)) = self.registry.iter().find(|(_, v)| **v == pid) {
            return Err(GlobalHostError::PidAlreadyRegistered {
                pid,
                name: existing_name.clone(),
            });
        }
        self.registry.insert(name, pid);
        Ok(())
    }

    /// Remove the registration for `name`.
    ///
    /// Returns `Err(NotRegistered)` if the name is not in the local registry.
    ///
    /// OTP `global:unregister_name/1` is a no-op for unknown names; we surface
    /// an error here so callers can distinguish.
    ///
    /// Reference: `global.erl:241-261`.
    pub fn unregister_name(&mut self, name: &Atom) -> Result<(), GlobalHostError> {
        if self.registry.remove(name).is_none() {
            return Err(GlobalHostError::NotRegistered { name: name.clone() });
        }
        Ok(())
    }

    /// Look up the pid registered under `name`, applying a liveness check for
    /// local pids.
    ///
    /// Mirrors OTP `global:where/1` (`global.erl:2070-2082`): if the pid
    /// belongs to this node incarnation (same node atom AND creation), it is
    /// checked via `Node::is_process_alive`; a dead local pid returns `None`
    /// even though the registry still holds the entry. Remote pids are returned
    /// as-is -- liveness of remote pids is the responsibility of the owning
    /// node.
    ///
    /// Erly models a live local process as one with a subscribed mailbox. A
    /// pid that was allocated but never subscribed, or whose mailbox was
    /// unsubscribed, reads as not alive.
    ///
    /// Returns `None` if the name is not registered locally.
    ///
    /// Reference: `global.erl:267-270`, `global.erl:2070-2082`.
    pub fn whereis_name(&self, node: &Node, name: &Atom) -> Option<Pid> {
        let pid = self.registry.get(name)?;
        if node.is_process_alive(pid) {
            Some(pid.clone())
        } else {
            None
        }
    }

    /// Send `message` to the pid registered under `name`.
    ///
    /// Returns `Err(NotRegistered)` if `name` is not in the local registry.
    ///
    /// Local-vs-remote routing uses `Node::is_local_pid`, which checks both
    /// the node name atom AND the creation counter. A pid carrying this node's
    /// name but a different creation (a previous incarnation) is NOT local and
    /// routes via distribution. Creation-based identity is fundamental to OTP
    /// distribution: the same name@host may be restarted, producing a new
    /// creation value; pids from a previous incarnation must not be routed as
    /// local.
    ///
    /// OTP `global:send/2` searches the cluster-wide ETS table; this
    /// implementation is local-only.
    ///
    /// Reference: `global.erl:277-300`.
    pub fn send(&self, node: &mut Node, name: &Atom, message: Term) -> Result<(), GlobalHostError> {
        let pid = self
            .registry
            .get(name)
            .ok_or_else(|| GlobalHostError::NotRegistered { name: name.clone() })?;

        let target = if node.is_local_pid(pid) {
            SendTarget::LocalPid(pid.clone())
        } else {
            SendTarget::RemotePid(pid.clone())
        };
        node.send(target, message)?;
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

    /// Process `NodeEvent`s from `Node::poll`.
    ///
    /// At v0.1 this method is a no-op: the local-only registry does not react
    /// to any node events. The `GlobalStrategy::HonestStub` in the node config
    /// handles the `GlobalProtocol` handshake messages; the host does not
    /// intercept them.
    pub fn handle_node_events(
        &mut self,
        _events: &[NodeEvent],
        _node: &mut Node,
    ) -> Result<(), GlobalHostError> {
        Ok(())
    }
}
