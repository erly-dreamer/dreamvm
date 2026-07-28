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
        if let Some(existing) = self.by_pid.get(&pid) {
            return Err(NodeError::PidAlreadyRegistered {
                pid,
                existing: existing.clone(),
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

    /// Remove the name mapping that points at `pid`.
    ///
    /// Used by the local-process teardown path (`terminate_local`): a
    /// terminating process holds only its pid, not its registered name, so the
    /// registry resolves the reverse direction. A no-op when `pid` holds no
    /// name. A pid can hold at most one name because `register_name` updates
    /// the forward and reverse indexes together and rejects a second name.
    pub fn unregister_pid(&mut self, pid: &Pid) {
        if let Some(name) = self.by_pid.remove(pid) {
            self.names.remove(&name);
        }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn pid(id: u32) -> Pid {
        Pid::new(Atom::known("test@host"), id, 0, 1)
    }

    #[test]
    fn one_pid_cannot_hold_two_names() {
        let mut registry = NamedProcessRegistry::new();
        let process = pid(1);
        let first = Atom::known("first");
        let second = Atom::known("second");

        registry
            .register_name(first.clone(), process.clone())
            .expect("first registration succeeds");
        let error = registry
            .register_name(second.clone(), process.clone())
            .expect_err("second name for one pid is rejected");

        assert!(matches!(
            error,
            NodeError::PidAlreadyRegistered {
                pid,
                existing
            } if pid == process && existing == first
        ));
        assert_eq!(registry.whereis(&second), None);
    }

    #[test]
    fn unregister_pid_removes_both_indexes() {
        let mut registry = NamedProcessRegistry::new();
        let process = pid(1);
        let name = Atom::known("worker");
        registry
            .register_name(name.clone(), process.clone())
            .expect("registration succeeds");

        registry.unregister_pid(&process);

        assert_eq!(registry.whereis(&name), None);
        assert_eq!(registry.find_name_for_pid(&process), None);
    }
}
