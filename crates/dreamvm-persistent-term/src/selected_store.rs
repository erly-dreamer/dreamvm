//! Selected table authority over immutable resident-term Store versions.

use std::sync::{RwLock, RwLockReadGuard, RwLockWriteGuard};

use dreamvm_term::{
    OwnedTerm, ResidentPersistentTermEraseFailure, ResidentPersistentTermInfoCursor,
    ResidentPersistentTermLookupFailure, ResidentPersistentTermMutationFailure,
    ResidentPersistentTermPutNewOutcome, ResidentPersistentTermRejection,
    ResidentPersistentTermSnapshot, ResidentPersistentTermStoreVersion, VmIdentityDomain,
};

/// Outcome of one selected `persistent_term:put_new/2` transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResidentPutNewOutcome {
    /// The key was absent and the value was installed.
    Inserted,
    /// The key already held an exactly equal value.
    AlreadyPresentSame,
    /// The key already held a different value.
    AlreadyPresentDifferent,
}

/// Per-VM selected persistent-term owner.
///
/// The lock protects only publication of one immutable Store version. Point
/// preparation happens while the write lock holds the exact current version,
/// then the allocation-complete replacement is swapped without further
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
        self.current
            .read()
            .expect("selected persistent-term table poisoned")
    }

    fn write(&self) -> RwLockWriteGuard<'_, ResidentPersistentTermStoreVersion> {
        self.current
            .write()
            .expect("selected persistent-term table poisoned")
    }

    /// Borrow the exact VM identity domain owned by this table.
    #[must_use]
    pub fn vm_domain(&self) -> &VmIdentityDomain {
        &self.vm
    }

    /// Clone the immutable current version under the publication lock.
    #[must_use]
    pub fn snapshot_version(&self) -> ResidentPersistentTermStoreVersion {
        self.read().clone()
    }

    /// Retain one coherent current version for bounded physical traversal.
    #[must_use]
    pub fn begin_snapshot(&self) -> ResidentPersistentTermSnapshot {
        self.snapshot_version().begin_snapshot()
    }

    /// Retain one coherent current version for bounded `info/0` measurement.
    #[must_use]
    pub fn begin_info(&self) -> ResidentPersistentTermInfoCursor {
        self.snapshot_version().begin_info()
    }

    /// Look up one independently owned key in the exact current version.
    pub fn lookup(
        &self,
        key: OwnedTerm,
    ) -> Result<Option<OwnedTerm>, ResidentPersistentTermLookupFailure> {
        self.read().lookup(key)
    }

    /// Atomically install one last-wins key-value pair.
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

    /// Atomically install an absent key or compare its existing value exactly.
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

    /// Atomically erase one exact key.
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
    pub fn snapshot(&self) -> Result<Vec<(OwnedTerm, OwnedTerm)>, ResidentPersistentTermRejection> {
        self.snapshot_version().snapshot()
    }

    /// Return the exact current entry count and known retained byte estimate.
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
}
