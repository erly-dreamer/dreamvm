//! Named-process registry: name -> pid mapping.
#![allow(missing_docs)]

use std::collections::HashMap;

use erly_symbols::{Atom, Pid};

use crate::error::NodeError;

pub struct NamedProcessRegistry {
    map: HashMap<Atom, Pid>,
}

impl Default for NamedProcessRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl NamedProcessRegistry {
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
        }
    }

    pub fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), NodeError> {
        if let Some(current) = self.map.get(&name) {
            return Err(NodeError::NameAlreadyRegistered {
                name,
                current: current.clone(),
            });
        }
        self.map.insert(name, pid);
        Ok(())
    }

    pub fn unregister_name(&mut self, name: Atom) -> Result<(), NodeError> {
        if self.map.remove(&name).is_none() {
            return Err(NodeError::NameNotRegistered { name });
        }
        Ok(())
    }

    /// Remove every name mapping that points at `pid`.
    ///
    /// Used by the local-process teardown path (`Node::terminate_local`): a
    /// terminating process holds only its pid, not its registered name, so the
    /// registry resolves the reverse direction. A no-op when `pid` holds no
    /// name. (A pid can hold at most one name under the `register_name`
    /// invariant, but the scan tolerates more without relying on that.)
    pub fn unregister_pid(&mut self, pid: &Pid) {
        self.map.retain(|_, registered| registered != pid);
    }

    pub fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.map.get(name).cloned()
    }

    /// Reverse lookup: return the name registered to `pid`, if any.
    ///
    /// O(N) scan over the registry; toolbox-grade scale (tens of registered
    /// names per node) makes this fine. Called by `NodeCore::register_name`
    /// to enforce OTP's "a pid holds at most one name" rule.
    pub fn find_name_for_pid(&self, pid: &Pid) -> Option<Atom> {
        self.map
            .iter()
            .find(|(_, registered)| *registered == pid)
            .map(|(name, _)| name.clone())
    }

    pub fn registered_names(&self) -> Vec<Atom> {
        let mut names: Vec<Atom> = self.map.keys().cloned().collect();
        names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        names
    }
}
