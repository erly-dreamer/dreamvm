//! Private exact target cohorts for inbound registered-name monitor cleanup.
//!
//! Forward bindings remain authoritative. Every mutation holds the original
//! shared write guard; reverse keys retain the original transport peer and
//! reference wrapper, never a node reconstructed from the reference or PID.
use std::collections::{HashMap, HashSet};

use super::{DreamRef, NodeName, Pid, PreparedDistNameMonitorBindFailure};

type BindingKey = (NodeName, DreamRef);

pub(super) struct InboundDistNameMonitors {
    forward: HashMap<BindingKey, Pid>,
    by_target: HashMap<Pid, HashSet<BindingKey>>,
}

impl InboundDistNameMonitors {
    pub(super) fn new() -> Self {
        Self { forward: HashMap::new(), by_target: HashMap::new() }
    }

    pub(super) fn get(&self, key: &BindingKey) -> Option<&Pid> {
        self.forward.get(key)
    }

    pub(super) fn keys(&self) -> impl Iterator<Item = &BindingKey> {
        self.forward.keys()
    }

    // A new cohort stays local until all fallible capacity is admitted. An
    // existing cohort may grow its capacity on refusal, but gains no key.
    fn try_prepare_target(
        &mut self,
        target: &Pid,
    ) -> Result<Option<HashSet<BindingKey>>, std::collections::TryReserveError> {
        if let Some(keys) = self.by_target.get_mut(target) {
            keys.try_reserve(1)?;
            Ok(None)
        } else {
            self.by_target.try_reserve(1)?;
            let mut keys = HashSet::new();
            keys.try_reserve(1)?;
            Ok(Some(keys))
        }
    }

    fn prepare_target(&mut self, target: &Pid) -> Option<HashSet<BindingKey>> {
        if let Some(keys) = self.by_target.get_mut(target) {
            keys.reserve(1);
            None
        } else {
            self.by_target.reserve(1);
            Some(HashSet::with_capacity(1))
        }
    }

    fn install_target_key(
        &mut self,
        key: BindingKey,
        target: &Pid,
        prepared: Option<HashSet<BindingKey>>,
    ) {
        if let Some(keys) = prepared {
            self.by_target.insert(target.clone(), keys);
        }
        self.by_target.get_mut(target)
            .expect("an admitted binding retains its target cohort")
            .insert(key);
    }

    fn detach_target_key(&mut self, key: &BindingKey) {
        let Some(target) = self.forward.get(key) else { return };
        let keys = self.by_target.get_mut(target)
            .expect("every forward binding retains its target cohort");
        assert!(keys.remove(key), "the cohort contains the exact original binding key");
        if keys.is_empty() {
            self.by_target.remove(target);
        }
    }

    pub(super) fn try_insert_fresh(
        &mut self,
        key: BindingKey,
        target: Pid,
    ) -> Result<(), PreparedDistNameMonitorBindFailure> {
        // Preserve the original forward-reserve-before-Occupied ordering.
        self.forward.try_reserve(1)
            .map_err(|_| PreparedDistNameMonitorBindFailure::Storage)?;
        if self.forward.contains_key(&key) {
            return Err(PreparedDistNameMonitorBindFailure::Occupied);
        }
        let prepared = self.try_prepare_target(&target)
            .map_err(|_| PreparedDistNameMonitorBindFailure::Storage)?;
        self.install_target_key(key.clone(), &target, prepared);
        self.forward.insert(key, target);
        Ok(())
    }

    pub(super) fn insert(&mut self, key: BindingKey, target: Pid) -> Option<Pid> {
        self.forward.reserve(1);
        let prepared = self.prepare_target(&target);
        if self.forward.get(&key) != Some(&target) {
            self.detach_target_key(&key);
        }
        self.install_target_key(key.clone(), &target, prepared);
        self.forward.insert(key, target)
    }

    pub(super) fn remove(&mut self, key: &BindingKey) -> Option<Pid> {
        self.detach_target_key(key);
        self.forward.remove(key)
    }

    pub(super) fn remove_target(&mut self, target: &Pid) {
        if let Some(keys) = self.by_target.remove(target) {
            for key in keys {
                assert_eq!(self.forward.get(&key), Some(target),
                    "the original binding still belongs to this target");
                self.forward.remove(&key);
            }
        }
    }

    pub(super) fn clear(&mut self) {
        self.forward.clear();
        self.by_target.clear();
    }

    #[cfg(test)]
    pub(super) fn assert_consistent(&self) {
        let mut expected: HashMap<Pid, HashSet<BindingKey>> = HashMap::new();
        for (key, target) in &self.forward {
            expected.entry(target.clone()).or_default().insert(key.clone());
        }
        assert_eq!(self.by_target, expected);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::VmIdentityDomain;

    #[test]
    fn target_cohorts_preserve_transport_keys_full_pid_identity_and_overwrites() {
        let domain = VmIdentityDomain::new();
        let foreign = VmIdentityDomain::new();
        let first = domain.mint_pid(8, 0).unwrap();
        let second = domain.mint_pid(9, 0).unwrap();
        let foreign_first = foreign.mint_pid(8, 0).unwrap();
        let wire = erly_symbols::Atom::known("wire@other");
        let reference = DreamRef::external(erly_symbols::Ref::new(wire.clone(), 1, &[73]).unwrap());
        let other_ref = DreamRef::external(erly_symbols::Ref::new(wire, 1, &[74]).unwrap());
        let peer_a = NodeName::parse("peer_a@host").unwrap();
        let peer_b = NodeName::parse("peer_b@host").unwrap();
        let key_a = (peer_a.clone(), reference.clone());
        let key_b = (peer_b, reference);
        let key_foreign = (peer_a, other_ref);
        let mut index = InboundDistNameMonitors::new();
        index.try_insert_fresh(key_a.clone(), first.clone()).unwrap();
        index.try_insert_fresh(key_b.clone(), second.clone()).unwrap();
        index.insert(key_foreign.clone(), foreign_first.clone());
        assert_eq!(index.try_insert_fresh(key_a.clone(), second.clone()),
            Err(PreparedDistNameMonitorBindFailure::Occupied));
        index.assert_consistent();
        assert_eq!(index.insert(key_a.clone(), first.clone()), Some(first.clone()));
        index.assert_consistent();
        assert_eq!(index.insert(key_a.clone(), second.clone()), Some(first.clone()));
        index.assert_consistent();
        index.remove_target(&first);
        assert_eq!(index.get(&key_a), Some(&second));
        assert_eq!(index.get(&key_foreign), Some(&foreign_first));
        index.remove_target(&foreign_first);
        assert_eq!(index.get(&key_foreign), None);
        assert_eq!(index.get(&key_b), Some(&second));
        index.assert_consistent();
        index.remove_target(&second);
        assert!(index.forward.is_empty());
        index.assert_consistent();
        index.insert(key_a, first);
        index.clear();
        index.assert_consistent();
    }
}
