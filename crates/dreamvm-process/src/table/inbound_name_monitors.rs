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
}
