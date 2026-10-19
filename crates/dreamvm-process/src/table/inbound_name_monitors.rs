//! Private numeric target buckets for inbound registered-name monitor cleanup.
//!
//! Forward bindings remain authoritative. Every mutation holds the original
//! shared write guard; reverse keys retain the original transport peer and
//! reference wrapper, never a node reconstructed from the reference or PID.
//! Bound forward keys retain the original HashMap Hash/Eq stability contract;
//! distribution teardown clears them before retiring the old incarnation.
//! Targets are values and may change wire equality: numeric collisions are
//! filtered against their current full forward value, never treated as identity.
#![allow(
    clippy::mutable_key_type,
    reason = "reverse cohorts clone the forward binding's exact peer/reference keys, whose existing protocol stability ends when peer or VM-incarnation teardown removes the binding"
)]

use std::collections::{HashMap, HashSet, hash_map::Entry};

use super::{DreamRef, NodeName, Pid, PreparedDistNameMonitorBindFailure};

type BindingKey = (NodeName, DreamRef);
// Equal PIDs necessarily have equal numbers. This is only a candidate filter:
// current full PID equality, including changing wire identity, stays authoritative.
type TargetBucket = (u32, u32);

fn target_bucket(target: &Pid) -> TargetBucket {
    (target.id(), target.serial())
}

pub(super) struct InboundDistNameMonitors {
    forward: HashMap<BindingKey, Pid>,
    by_bucket: HashMap<TargetBucket, HashSet<BindingKey>>,
}

impl InboundDistNameMonitors {
    pub(super) fn new() -> Self {
        Self {
            forward: HashMap::new(),
            by_bucket: HashMap::new(),
        }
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
        by_bucket: &mut HashMap<TargetBucket, HashSet<BindingKey>>,
        bucket: TargetBucket,
    ) -> Result<Option<HashSet<BindingKey>>, std::collections::TryReserveError> {
        if let Some(keys) = by_bucket.get_mut(&bucket) {
            keys.try_reserve(1)?;
            Ok(None)
        } else {
            by_bucket.try_reserve(1)?;
            let mut keys = HashSet::new();
            keys.try_reserve(1)?;
            Ok(Some(keys))
        }
    }

    fn prepare_target(
        by_bucket: &mut HashMap<TargetBucket, HashSet<BindingKey>>,
        bucket: TargetBucket,
    ) -> Option<HashSet<BindingKey>> {
        if let Some(keys) = by_bucket.get_mut(&bucket) {
            keys.reserve(1);
            None
        } else {
            by_bucket.reserve(1);
            Some(HashSet::with_capacity(1))
        }
    }

    fn install_target_key(
        by_bucket: &mut HashMap<TargetBucket, HashSet<BindingKey>>,
        key: BindingKey,
        bucket: TargetBucket,
        prepared: Option<HashSet<BindingKey>>,
    ) {
        if let Some(keys) = prepared {
            by_bucket.insert(bucket, keys);
        }
        by_bucket
            .get_mut(&bucket)
            .expect("an admitted binding retains its target cohort")
            .insert(key);
    }

    fn detach_target_key(
        by_bucket: &mut HashMap<TargetBucket, HashSet<BindingKey>>,
        key: &BindingKey,
        bucket: TargetBucket,
    ) {
        let keys = by_bucket
            .get_mut(&bucket)
            .expect("every forward binding retains its target cohort");
        assert!(
            keys.remove(key),
            "the cohort contains the exact original binding key"
        );
        if keys.is_empty() {
            by_bucket.remove(&bucket);
        }
    }

    pub(super) fn try_insert_fresh(
        &mut self,
        key: BindingKey,
        target: Pid,
    ) -> Result<(), PreparedDistNameMonitorBindFailure> {
        // Preserve the original forward-reserve-before-Occupied ordering.
        self.forward
            .try_reserve(1)
            .map_err(|_| PreparedDistNameMonitorBindFailure::Storage)?;
        let Entry::Vacant(entry) = self.forward.entry(key) else {
            return Err(PreparedDistNameMonitorBindFailure::Occupied);
        };
        let bucket = target_bucket(&target);
        let prepared = Self::try_prepare_target(&mut self.by_bucket, bucket)
            .map_err(|_| PreparedDistNameMonitorBindFailure::Storage)?;
        Self::install_target_key(&mut self.by_bucket, entry.key().clone(), bucket, prepared);
        entry.insert(target);
        Ok(())
    }

    pub(super) fn insert(&mut self, key: BindingKey, target: Pid) -> Option<Pid> {
        self.forward.reserve(1);
        let entry = self.forward.entry(key);
        let bucket = target_bucket(&target);
        let prepared = Self::prepare_target(&mut self.by_bucket, bucket);
        if let Entry::Occupied(occupied) = &entry {
            let old_bucket = target_bucket(occupied.get());
            if old_bucket != bucket {
                Self::detach_target_key(&mut self.by_bucket, entry.key(), old_bucket);
            }
        }
        // Entry retains one canonical binding across disjoint bucket admission;
        // an equal incoming reference origin is never probed again.
        Self::install_target_key(&mut self.by_bucket, entry.key().clone(), bucket, prepared);
        match entry {
            Entry::Occupied(mut occupied) => Some(occupied.insert(target)),
            Entry::Vacant(vacant) => {
                vacant.insert(target);
                None
            }
        }
    }

    pub(super) fn remove(&mut self, key: &BindingKey) -> Option<Pid> {
        let (stored_key, target) = self.forward.remove_entry(key)?;
        Self::detach_target_key(&mut self.by_bucket, &stored_key, target_bucket(&target));
        Some(target)
    }

    pub(super) fn remove_target(&mut self, target: &Pid) {
        let bucket = target_bucket(target);
        let forward = &mut self.forward;
        if let Some(keys) = self.by_bucket.get_mut(&bucket) {
            keys.retain(|key| {
                let bound = forward
                    .get(key)
                    .expect("every bucket key retains its original forward binding");
                if bound == target {
                    forward.remove(key);
                    false
                } else {
                    true
                }
            });
            if keys.is_empty() {
                self.by_bucket.remove(&bucket);
            }
        }
    }

    pub(super) fn clear(&mut self) {
        self.forward.clear();
        self.by_bucket.clear();
    }

    #[cfg(test)]
    pub(super) fn assert_consistent(&self) {
        let mut expected: HashMap<TargetBucket, HashSet<BindingKey>> = HashMap::new();
        for (key, target) in &self.forward {
            expected
                .entry(target_bucket(target))
                .or_default()
                .insert(key.clone());
        }
        assert_eq!(self.by_bucket, expected);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dreamvm_term::VmIdentityDomain;

    #[test]
    fn target_buckets_preserve_transport_keys_full_pid_equality_and_overwrites() {
        let domain = VmIdentityDomain::new();
        let foreign = VmIdentityDomain::new();
        let first = domain.mint_pid(8, 0).unwrap();
        let second = domain.mint_pid(9, 0).unwrap();
        let foreign_first = foreign.mint_pid(8, 0).unwrap();
        assert_eq!(
            first, foreign_first,
            "different non-distributed VM origins can have equal current wire identities"
        );
        let wire = erly_symbols::Atom::known("wire@other");
        let reference = DreamRef::external(erly_symbols::Ref::new(wire.clone(), 1, &[73]).unwrap());
        let other_ref = DreamRef::external(erly_symbols::Ref::new(wire, 1, &[74]).unwrap());
        let peer_a = NodeName::parse("peer_a@host").unwrap();
        let peer_b = NodeName::parse("peer_b@host").unwrap();
        let key_a = (peer_a.clone(), reference.clone());
        let key_b = (peer_b, reference);
        let key_foreign = (peer_a, other_ref);
        let mut index = InboundDistNameMonitors::new();
        index
            .try_insert_fresh(key_a.clone(), first.clone())
            .unwrap();
        index
            .try_insert_fresh(key_b.clone(), second.clone())
            .unwrap();
        index.insert(key_foreign.clone(), foreign_first.clone());
        assert_eq!(
            index.try_insert_fresh(key_a.clone(), second.clone()),
            Err(PreparedDistNameMonitorBindFailure::Occupied)
        );
        index.assert_consistent();
        assert_eq!(
            index.insert(key_a.clone(), first.clone()),
            Some(first.clone())
        );
        index.assert_consistent();
        assert_eq!(
            index.insert(key_a.clone(), second.clone()),
            Some(first.clone())
        );
        index.assert_consistent();
        index.remove_target(&first);
        assert_eq!(index.get(&key_a), Some(&second));
        assert_eq!(
            index.get(&key_foreign),
            None,
            "full current equality governs removal"
        );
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

    #[test]
    fn target_wire_equality_may_split_and_merge_without_changing_binding_keys() {
        use dreamvm_term::{NodeIdentityReservation, VmIdentityRuntimeOwner};
        let first_vm = VmIdentityDomain::new();
        let _first_owner = VmIdentityRuntimeOwner::new(first_vm.clone());
        let second_vm = VmIdentityDomain::new();
        let _second_owner = VmIdentityRuntimeOwner::new(second_vm.clone());
        let first = first_vm.mint_pid(8, 0).unwrap();
        let second = second_vm.mint_pid(8, 0).unwrap();
        assert_eq!(
            first, second,
            "initial non-distributed wire identities match"
        );
        // Neither key belongs to either target VM, so publishing/resetting a
        // target cannot alter the original forward map's key equality.
        let reference = DreamRef::external(
            erly_symbols::Ref::new(erly_symbols::Atom::known("stable_wire@other"), 1, &[80])
                .unwrap(),
        );
        let key_a = (
            NodeName::parse("stable_peer_a@host").unwrap(),
            reference.clone(),
        );
        let key_b = (NodeName::parse("stable_peer_b@host").unwrap(), reference);
        let mut index = InboundDistNameMonitors::new();
        index.insert(key_a.clone(), first.clone());
        index.insert(key_b.clone(), second.clone());
        let incarnation = first_vm.begin_distribution_incarnation().unwrap();
        let mut reservation = NodeIdentityReservation::select(
            NodeName::parse("f208_target_identity@host").unwrap(),
            4,
        );
        first_vm
            .activate_distribution(&incarnation, &mut reservation)
            .unwrap();
        assert_ne!(
            first, second,
            "target equality split after real publication"
        );
        index.remove_target(&first);
        assert_eq!(index.get(&key_a), None);
        assert_eq!(
            index.get(&key_b),
            Some(&second),
            "numeric-collision nonmatch survives"
        );
        index.assert_consistent();

        index.insert(key_a.clone(), first.clone());
        first_vm.finish_distribution_stop(incarnation).unwrap();
        assert_eq!(
            first, second,
            "target equality merged after real incarnation stop"
        );
        index.remove_target(&second);
        assert_eq!(index.get(&key_a), None);
        assert_eq!(index.get(&key_b), None);
        index.assert_consistent();
    }

    #[test]
    fn paired_mutations_keep_the_original_forward_reference_origin() {
        use dreamvm_term::{NodeIdentityReservation, VmIdentityRuntimeOwner};
        let original_vm = VmIdentityDomain::new();
        let _original_owner = VmIdentityRuntimeOwner::new(original_vm.clone());
        let incoming_vm = VmIdentityDomain::new();
        let _incoming_owner = VmIdentityRuntimeOwner::new(incoming_vm.clone());
        let peer = NodeName::parse("original_transport@host").unwrap();
        let original_key = (peer.clone(), original_vm.mint_ref([1, 0, 80]).unwrap());
        let incoming_key = (peer, incoming_vm.mint_ref([1, 0, 80]).unwrap());
        assert_eq!(
            original_key, incoming_key,
            "equal incoming references have distinct VM origins"
        );
        let first = original_vm.mint_pid(8, 0).unwrap();
        let second = original_vm.mint_pid(9, 0).unwrap();
        let mut index = InboundDistNameMonitors::new();
        index.insert(original_key.clone(), first.clone());
        assert_eq!(
            index.remove(&incoming_key),
            Some(first.clone()),
            "removal through an equal probe detaches the actual stored key"
        );
        index.assert_consistent();
        assert_eq!(index.get(&original_key), None);
        index.insert(original_key.clone(), first.clone());
        assert_eq!(
            index.insert(incoming_key.clone(), second.clone()),
            Some(first)
        );
        let incarnation = incoming_vm.begin_distribution_incarnation().unwrap();
        let mut reservation = NodeIdentityReservation::select(
            NodeName::parse("f208_unbound_incoming_identity@host").unwrap(),
            4,
        );
        incoming_vm
            .activate_distribution(&incarnation, &mut reservation)
            .unwrap();
        assert_ne!(original_key, incoming_key);
        assert_eq!(index.get(&original_key), Some(&second));
        assert_eq!(index.get(&incoming_key), None);
        index.assert_consistent();
        index.remove_target(&second);
        assert_eq!(
            index.get(&original_key),
            None,
            "reverse removal uses the original stable forward reference wrapper"
        );
        index.assert_consistent();
        incoming_vm.finish_distribution_stop(incarnation).unwrap();
    }
}
