//! Named-process registry: name -> pid mapping.
#![allow(missing_docs)]

use std::collections::HashMap;

use erly_symbols::{Atom, Pid};

use crate::error::NodeError;

pub struct NamedProcessRegistry {
    /// Forward map: name -> pid. Authoritative for `whereis`.
    names: HashMap<Atom, Pid>,
    /// Reverse index: pid -> name. Populated alongside `names` so
    /// [`find_name_for_pid`] is an O(1) lookup rather than an O(N) scan over
    /// every name. OTP's `register/2` rule allows at most one name per pid;
    /// the index reflects that 1:1 shape directly.
    ///
    /// [`find_name_for_pid`]: NamedProcessRegistry::find_name_for_pid
    by_pid: HashMap<Pid, Atom>,
}

impl Default for NamedProcessRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl NamedProcessRegistry {
    pub fn new() -> Self {
        Self {
            names: HashMap::new(),
            by_pid: HashMap::new(),
        }
    }

    pub fn register_name(&mut self, name: Atom, pid: Pid) -> Result<(), NodeError> {
        if let Some(current) = self.names.get(&name) {
            return Err(NodeError::NameAlreadyRegistered {
                name,
                current: current.clone(),
            });
        }
        self.by_pid.insert(pid.clone(), name.clone());
        self.names.insert(name, pid);
        Ok(())
    }

    pub fn unregister_name(&mut self, name: Atom) -> Result<(), NodeError> {
        match self.names.remove(&name) {
            Some(pid) => {
                self.by_pid.remove(&pid);
                Ok(())
            }
            None => Err(NodeError::NameNotRegistered { name }),
        }
    }

    /// Remove every name mapping that points at `pid`.
    ///
    /// Used by the local-process teardown path (`terminate_local`): a
    /// terminating process holds only its pid, not its registered name, so the
    /// registry resolves the reverse direction. A no-op when `pid` holds no
    /// name. (A pid can hold at most one name under the `register_name`
    /// invariant, but the path tolerates more without relying on that.)
    pub fn unregister_pid(&mut self, pid: &Pid) {
        if let Some(name) = self.by_pid.remove(pid) {
            self.names.remove(&name);
        }
        // Defensive: if the reverse index ever lagged the forward map (older
        // history, or a future code path that bypasses register_name), drop any
        // stale forward entries too. Cheap when the invariant holds.
        self.names.retain(|_, registered| registered != pid);
    }

    pub fn whereis(&self, name: &Atom) -> Option<Pid> {
        self.names.get(name).cloned()
    }

    /// Reverse lookup: return the name registered to `pid`, if any.
    ///
    /// O(1) via the `by_pid` index. Called by `NodeCore::register_name` to
    /// enforce OTP's "a pid holds at most one name" rule.
    pub fn find_name_for_pid(&self, pid: &Pid) -> Option<Atom> {
        self.by_pid.get(pid).cloned()
    }

    pub fn registered_names(&self) -> Vec<Atom> {
        let mut names: Vec<Atom> = self.names.keys().cloned().collect();
        names.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        names
    }
}
