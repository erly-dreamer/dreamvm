//! Per-VM table authority over immutable resident-term Store versions.

use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_term::{
    OwnedTerm, OwnedTermCohort, ResidentPersistentTermCohortMutationFailure,
    ResidentPersistentTermEraseFailure, ResidentPersistentTermInfoCursor,
    ResidentPersistentTermLookupFailure, ResidentPersistentTermMutationFailure,
    ResidentPersistentTermPutNewOutcome, ResidentPersistentTermRejection,
    ResidentPersistentTermSnapshot, ResidentPersistentTermStoreVersion, VmIdentityDomain,
};

/// Outcome of one `persistent_term:put_new/2` transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentPutNewOutcome {
    /// The key was absent and the value was installed.
    Inserted,
    /// The key already held an exactly equal value.
    AlreadyPresentSame,
    /// The key already held a different value.
    AlreadyPresentDifferent,
}

/// Per-VM persistent-term owner.
///
/// One exclusive lock serializes the current-version key hash and semantic
/// comparison, immutable replacement preparation, and publication. The final
/// assignment swaps an allocation-complete version and performs no further
/// semantic work. Readers may clone a version in constant time and release the
/// lock before snapshot traversal or process import.
pub struct PersistentTermTable {
    vm: VmIdentityDomain,
    current: RwLock<ResidentPersistentTermStoreVersion>,
}

impl PersistentTermTable {
    /// Create an empty table in one exact VM identity domain.
    #[must_use]
    pub fn new_in_domain(vm: VmIdentityDomain) -> Self {
        Self {
            current: RwLock::new(ResidentPersistentTermStoreVersion::new(vm.clone())),
            vm,
        }
    }

    fn read(&self) -> RwLockReadGuard<'_, ResidentPersistentTermStoreVersion> {
        self.current.read().expect("persistent-term table poisoned")
    }

    fn write(&self) -> RwLockWriteGuard<'_, ResidentPersistentTermStoreVersion> {
        self.current
            .write()
            .expect("persistent-term table poisoned")
    }

    /// Borrow the exact VM identity domain owned by this table.
    #[must_use]
    pub fn vm_domain(&self) -> &VmIdentityDomain {
        &self.vm
    }

    /// Clone the immutable current version under the publication lock.
    pub fn snapshot_version(&self) -> ResidentPersistentTermStoreVersion {
        self.read().clone()
    }

    /// Retain one coherent current version for bounded physical traversal.
    pub fn begin_snapshot(&self) -> ResidentPersistentTermSnapshot {
        self.snapshot_version().begin_snapshot()
    }

    /// Retain one coherent current version for bounded `info/0` measurement.
    pub fn begin_info(&self) -> ResidentPersistentTermInfoCursor {
        self.snapshot_version().begin_info()
    }

    /// Look up one independently owned key in the exact current version.
    ///
    /// # Errors
    ///
    /// Returns the original key with its semantic or projection rejection.
    pub fn lookup(
        &self,
        key: OwnedTerm,
    ) -> Result<Option<OwnedTerm>, ResidentPersistentTermLookupFailure> {
        self.read().lookup(key)
    }

    /// Atomically install one last-wins key-value pair.
    ///
    /// # Errors
    ///
    /// Returns the original key and value if replacement preparation fails.
    /// The current version remains unchanged.
    ///
    /// # Panics
    ///
    /// Panics if the publication lock is poisoned or a successful put has no
    /// replacement version, violating the Store mutation invariant.
    pub fn put(
        &self,
        key: OwnedTerm,
        value: OwnedTerm,
    ) -> Result<(), ResidentPersistentTermMutationFailure> {
        let mut current = self.write();
        let mutation = current.put(key, value)?;
        let replacement = mutation
            .into_version()
            .expect("persistent-term put always prepares one Store version");
        *current = replacement;
        Ok(())
    }

    /// Atomically install one last-wins key-value cohort.
    ///
    /// The cohort must contain exactly two ordered roles: key, then value. The
    /// roles may share one qualified Fragment backing because this
    /// persistent-term entry retains them as one lifetime unit. This does not
    /// relax the independent-owner contract of ordinary Store mutation.
    ///
    /// # Errors
    ///
    /// Returns [`ResidentPersistentTermCohortMutationFailure`] with the exact
    /// cohort when validation, semantic work, or replacement preparation
    /// fails. The current Store version remains unchanged.
    ///
    /// # Panics
    ///
    /// Panics if the selected Store publication lock is poisoned.
    pub fn put_cohort(
        &self,
        cohort: OwnedTermCohort,
    ) -> Result<(), ResidentPersistentTermCohortMutationFailure> {
        let mut current = self.write();
        let mutation = current.put_cohort(cohort)?;
        let replacement = mutation
            .into_version()
            .expect("persistent-term cohort put always prepares one Store version");
        *current = replacement;
        Ok(())
    }

    /// Atomically publish `key -> value` only when the current value is not
    /// exactly equal to the candidate value.
    ///
    /// Returns `true` after publishing an insertion or replacement and
    /// `false` when the current immutable Store version already contains the
    /// exact value. A failure returns both candidate owners and leaves the
    /// current version unchanged. The exclusive lock covers comparison,
    /// replacement preparation, and publication; no semantic work follows the
    /// final version assignment.
    ///
    /// # Errors
    ///
    /// Returns [`ResidentPersistentTermMutationFailure`] when comparison or
    /// preparation cannot complete. The failure owns the unchanged candidate
    /// key and value.
    ///
    /// # Panics
    ///
    /// Panics if the selected Store publication lock is poisoned.
    pub fn put_if_changed(
        &self,
        key: OwnedTerm,
        value: OwnedTerm,
    ) -> Result<bool, ResidentPersistentTermMutationFailure> {
        let mut current = self.write();
        let mutation = current.put_if_changed(key, value)?;
        match mutation.outcome() {
            ResidentPersistentTermPutNewOutcome::Inserted => {
                *current = mutation
                    .into_version()
                    .expect("a changed persistent term prepares one Store version");
                Ok(true)
            }
            ResidentPersistentTermPutNewOutcome::AlreadyPresentSame => {
                debug_assert!(mutation.into_version().is_none());
                Ok(false)
            }
            ResidentPersistentTermPutNewOutcome::AlreadyPresentDifferent => {
                unreachable!("put_if_changed replaces every different value")
            }
        }
    }

    /// Atomically install an absent key or compare its existing value exactly.
    ///
    /// # Errors
    ///
    /// Returns the original key and value if comparison or preparation fails.
    /// The current version remains unchanged.
    ///
    /// # Panics
    ///
    /// Panics if the publication lock is poisoned or an inserted entry has no
    /// replacement version, violating the Store mutation invariant.
    pub fn put_new(
        &self,
        key: OwnedTerm,
        value: OwnedTerm,
    ) -> Result<ResidentPutNewOutcome, ResidentPersistentTermMutationFailure> {
        let mut current = self.write();
        let mutation = current.put_new(key, value)?;
        let outcome = match mutation.outcome() {
            ResidentPersistentTermPutNewOutcome::Inserted => {
                *current = mutation
                    .into_version()
                    .expect("an inserted persistent term prepares one Store version");
                ResidentPutNewOutcome::Inserted
            }
            ResidentPersistentTermPutNewOutcome::AlreadyPresentSame => {
                debug_assert!(mutation.into_version().is_none());
                ResidentPutNewOutcome::AlreadyPresentSame
            }
            ResidentPersistentTermPutNewOutcome::AlreadyPresentDifferent => {
                debug_assert!(mutation.into_version().is_none());
                ResidentPutNewOutcome::AlreadyPresentDifferent
            }
        };
        Ok(outcome)
    }

    /// Atomically install an absent key-value cohort or compare its existing
    /// value exactly.
    ///
    /// The cohort must contain exactly two ordered roles: key, then value. A
    /// shared qualified Fragment backing is retained as one persistent-term
    /// lifetime unit. An exactly equal existing value returns
    /// [`ResidentPutNewOutcome::AlreadyPresentSame`]; a different value returns
    /// [`ResidentPutNewOutcome::AlreadyPresentDifferent`] without publication.
    ///
    /// # Errors
    ///
    /// Returns [`ResidentPersistentTermCohortMutationFailure`] with the exact
    /// cohort when validation, semantic work, or insertion preparation fails.
    /// The current Store version remains unchanged.
    ///
    /// # Panics
    ///
    /// Panics if the selected Store publication lock is poisoned.
    pub fn put_new_cohort(
        &self,
        cohort: OwnedTermCohort,
    ) -> Result<ResidentPutNewOutcome, ResidentPersistentTermCohortMutationFailure> {
        let mut current = self.write();
        let mutation = current.put_new_cohort(cohort)?;
        let outcome = match mutation.outcome() {
            ResidentPersistentTermPutNewOutcome::Inserted => {
                *current = mutation
                    .into_version()
                    .expect("an inserted persistent-term cohort prepares one Store version");
                ResidentPutNewOutcome::Inserted
            }
            ResidentPersistentTermPutNewOutcome::AlreadyPresentSame => {
                debug_assert!(mutation.into_version().is_none());
                ResidentPutNewOutcome::AlreadyPresentSame
            }
            ResidentPersistentTermPutNewOutcome::AlreadyPresentDifferent => {
                debug_assert!(mutation.into_version().is_none());
                ResidentPutNewOutcome::AlreadyPresentDifferent
            }
        };
        Ok(outcome)
    }

    /// Atomically erase one exact key.
    ///
    /// # Errors
    ///
    /// Returns the original key if comparison or replacement preparation fails.
    /// The current version remains unchanged.
    pub fn erase(&self, key: OwnedTerm) -> Result<bool, ResidentPersistentTermEraseFailure> {
        let mut current = self.write();
        let erased = current.erase(key)?;
        let removed = erased.removed();
        *current = erased.into_version();
        Ok(removed)
    }

    /// Atomically replace the current table with one empty same-VM version.
    pub fn erase_all(&self) {
        let mut current = self.write();
        *current = ResidentPersistentTermStoreVersion::new(self.vm.clone());
    }

    /// Clone one coherent current snapshot without retaining the table lock.
    ///
    /// # Errors
    ///
    /// Returns a rejection if projecting or reserving the owned rows fails.
    pub fn snapshot(&self) -> Result<Vec<(OwnedTerm, OwnedTerm)>, ResidentPersistentTermRejection> {
        self.snapshot_version().snapshot()
    }

    /// Return the exact current entry count and known retained byte estimate.
    ///
    /// # Errors
    ///
    /// Returns a rejection if measuring the retained graph fails.
    pub fn info(&self) -> Result<(usize, u64), ResidentPersistentTermRejection> {
        let version = self.snapshot_version();
        Ok((version.len(), version.memory_bytes()?))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Barrier, mpsc};

    use super::*;

    fn small(value: i64) -> OwnedTerm {
        OwnedTerm::portable_small(value).unwrap()
    }

    #[test]
    fn tables_in_distinct_vm_domains_never_share_publication() {
        let first = PersistentTermTable::new_in_domain(VmIdentityDomain::new());
        let second = PersistentTermTable::new_in_domain(VmIdentityDomain::new());
        assert!(!first.vm_domain().same_vm(second.vm_domain()));
        first.put(small(1), small(10)).unwrap();
        assert!(second.lookup(small(1)).unwrap().is_none());
        assert_eq!(first.info().unwrap().0, 1);
        assert_eq!(second.info().unwrap().0, 0);
    }

    #[test]
    fn concurrent_put_new_publishes_one_exact_winner() {
        let table = Arc::new(PersistentTermTable::new_in_domain(VmIdentityDomain::new()));
        let start = Arc::new(Barrier::new(3));
        let (sender, receiver) = mpsc::channel();
        let mut writers = Vec::new();
        for value in [10, 20] {
            let table = Arc::clone(&table);
            let start = Arc::clone(&start);
            let sender = sender.clone();
            writers.push(std::thread::spawn(move || {
                start.wait();
                sender.send(table.put_new(small(7), small(value))).unwrap();
            }));
        }
        start.wait();
        let first = receiver.recv().unwrap().unwrap();
        let second = receiver.recv().unwrap().unwrap();
        for writer in writers {
            writer.join().unwrap();
        }
        assert!(matches!(
            (first, second),
            (
                ResidentPutNewOutcome::Inserted,
                ResidentPutNewOutcome::AlreadyPresentDifferent
            ) | (
                ResidentPutNewOutcome::AlreadyPresentDifferent,
                ResidentPutNewOutcome::Inserted
            )
        ));
        assert_eq!(table.info().unwrap().0, 1);
    }

    #[test]
    fn concurrent_put_if_changed_publishes_one_identical_candidate() {
        let table = Arc::new(PersistentTermTable::new_in_domain(VmIdentityDomain::new()));
        let start = Arc::new(Barrier::new(3));
        let (sender, receiver) = mpsc::channel();
        let mut writers = Vec::new();
        for _ in 0..2 {
            let table = Arc::clone(&table);
            let start = Arc::clone(&start);
            let sender = sender.clone();
            writers.push(std::thread::spawn(move || {
                start.wait();
                sender
                    .send(table.put_if_changed(small(7), small(10)))
                    .unwrap();
            }));
        }
        start.wait();
        let first = receiver.recv().unwrap().unwrap();
        let second = receiver.recv().unwrap().unwrap();
        for writer in writers {
            writer.join().unwrap();
        }
        assert_ne!(first, second, "only one identical candidate may publish");
        assert!(!table.put_if_changed(small(7), small(10)).unwrap());
        assert!(table.put_if_changed(small(7), small(11)).unwrap());
        assert_eq!(
            table.lookup(small(7)).unwrap().unwrap().as_portable_small(),
            Some(11)
        );
    }
}
